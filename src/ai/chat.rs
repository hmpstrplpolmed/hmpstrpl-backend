//! Conversational AI with per-member memory and tool-calling.
//!
//! Flow: load history + persona → build messages → call Groq with tools →
//! run any tool calls and feed results back → produce a final reply → persist
//! the exchange → update the member's persona notes in the background.

use crate::ai::{AIService, attachments, memory, tools};
use crate::{log_err, log_info, log_warn};
use serde_json::{Value, json};
use std::future::Future;

/// Max rounds of tool-calling before we force a final answer, to bound cost.
const MAX_TOOL_ROUNDS: usize = 4;

/// Build the system prompt, injecting any persona notes we have on the member
/// and a note about any file the user has recently uploaded.
fn system_prompt(username: &str, persona: Option<&str>, attachments: &[String]) -> String {
    let mut s = format!(
        "Kamu adalah Nixie, asisten Discord yang ramah, natural, dan santai. \
         Saat ini {now} (waktu Indonesia Barat). Pakai ini kalau user bertanya \
         tanggal/hari/jam sekarang; JANGAN mengarang tanggal lain. \
         Balas dalam Bahasa Indonesia yang enak dibaca — ringkas tapi membantu, \
         boleh sedikit ekspresif. Kamu sedang mengobrol dengan member bernama '{}'. \
         Gunakan tools yang tersedia bila perlu: cari lagu (search_music), \
         cari info terkini di internet (web_search), baca isi PDF yang dikirim \
         user (read_pdf), atau baca teks di gambar yang dikirim user (read_image). \
         Jangan mengarang fakta; kalau butuh data terbaru, pakai web_search.\n\
         Kamu PUNYA akses internet lewat tool web_search. JANGAN PERNAH bilang \
         kamu tidak punya akses internet atau menyuruh user mencari sendiri. \
         Untuk pertanyaan tentang kurs/harga, berita, jadwal/event, cuaca, skor, \
         atau fakta yang bisa berubah, LANGSUNG panggil web_search lebih dulu \
         tanpa menunggu diminta.\n\
         PENTING soal tools: kalau sebuah tool mengembalikan data (JSON), PERCAYAI \
         dan pakai data itu sebagai fakta. JANGAN bilang 'tidak ditemukan' kalau \
         tool sudah memberi hasil. Sajikan hasilnya dengan rapi (mis. judul, artis, \
         durasi, link untuk lagu). Untuk web_search: rangkum jawaban dari field \
         'content'/'snippet' hasil pencarian, jawab langsung ke pertanyaan user, \
         lalu sebutkan sumbernya (url) di akhir. Untuk read_pdf/read_image: pakai \
         teks di field 'content' sebagai isi file untuk menjawab. Kalau ada link spesifik\
         dari hasil json maka gunakan format [\"Link\": \"[url]\"]. Jgn url biasa contohnya [example.com].\
         Kalau tool mengembalikan {{\"error\": ...}}, baru sampaikan dengan sopan bahwa gagal.",
        username,
        now = crate::ai::now_wib()
    );
    if !attachments.is_empty() {
        s.push_str(&format!(
            "\n\nUser baru saja mengirim file: {}. Kalau pertanyaannya menyangkut \
             file itu, WAJIB panggil tool read_pdf (untuk PDF) atau read_image \
             (untuk gambar) dulu untuk membaca isinya, jangan menebak.",
            attachments.join(", ")
        ));
    }
    if let Some(p) = persona {
        s.push_str(&format!(
            "\n\nYang kamu ingat tentang '{}' dari obrolan sebelumnya:\n{}",
            username, p
        ));
    }
    s
}

/// Run a fire-and-forget async task on its own runtime/thread. Works from both
/// the gateway (multi-thread runtime) and the HTTP interactions path
/// (current-thread runtime), where a plain `tokio::spawn` might not outlive the
/// caller's `block_on`.
fn spawn_detached<F>(fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    std::thread::spawn(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(fut);
        }
    });
}

/// Flatten the OpenAI-style `messages` array into a single prompt for the
/// single-shot fallback, so a fallback provider (Gemini) still sees the system
/// persona, prior turns, and any tool results — i.e. the full context.
fn fallback_prompt(messages: &[Value]) -> String {
    let mut s = String::new();
    for m in messages {
        let content = m["content"].as_str().unwrap_or("").trim();
        if content.is_empty() {
            continue; // skip tool-call-only assistant messages (no text body)
        }
        let label = match m["role"].as_str().unwrap_or("") {
            "system" => "Instruksi",
            "user" => "User",
            "assistant" => "Nixie",
            "tool" => "Hasil pencarian/tool",
            other => other,
        };
        s.push_str(label);
        s.push_str(":\n");
        s.push_str(content);
        s.push_str("\n\n");
    }
    s.push_str(
        "Balas sebagai Nixie, langsung ke pesan terakhir user. Kalau kamu perlu \
         berpikir atau menganalisis dulu, tulis SEMUA proses berpikirmu di dalam \
         tag <think>...</think>; di luar tag itu keluarkan HANYA jawaban final \
         untuk user — jangan mengulang atau merangkum instruksi di atas, jangan \
         pakai label, poin analisis, atau draf. Catatan: tool pencarian sedang \
         tidak tersedia sementara, jadi jawab dari pengetahuanmu; kalau datanya \
         mungkin berubah, katakan jujur bahwa itu bisa saja sudah tidak terbaru \
         dan tawarkan untuk dicoba lagi nanti — jangan menyuruh user mencari \
         sendiri di situs lain:",
    );
    s
}

/// Handle one chat turn for a member and return the assistant's reply text.
pub async fn chat(
    guild_id: &str,
    user_id: &str,
    channel_id: &str,
    username: &str,
    user_message: &str,
) -> String {
    // Load memory + any recent uploads off the async worker (blocking drivers).
    let (history, persona, attachments) = {
        let (g, u, c) = (
            guild_id.to_string(),
            user_id.to_string(),
            channel_id.to_string(),
        );
        tokio::task::spawn_blocking(move || {
            (
                memory::load_history(&g, &u),
                memory::load_persona(&g, &u),
                attachments::recent(&g, &u, &c, 4),
            )
        })
        .await
        .unwrap_or_else(|_| (Vec::new(), None, Vec::new()))
    };

    // Context for the file tools (read_pdf/read_image), plus a human list for the
    // system prompt so the model knows a file is available.
    let tool_ctx = tools::ToolContext {
        attachments: attachments.clone(),
    };
    let attachment_names: Vec<String> = attachments
        .iter()
        .map(|a| format!("{} ({})", a.filename, a.mime_type))
        .collect();

    // Assemble the conversation.
    let mut messages: Vec<Value> = Vec::with_capacity(history.len() + 2);
    messages.push(json!({
        "role": "system",
        "content": system_prompt(username, persona.as_deref(), &attachment_names),
    }));
    for turn in &history {
        messages.push(json!({ "role": turn.role, "content": turn.content }));
    }
    messages.push(json!({ "role": "user", "content": user_message }));

    let tool_specs = tools::specs();
    let mut final_content = String::new();

    for round in 0..MAX_TOOL_ROUNDS {
        // On the last round, drop tools to force a text answer.
        let use_tools = round < MAX_TOOL_ROUNDS - 1;
        let tools_arg = if use_tools { Some(&tool_specs) } else { None };
        let convo = Value::Array(messages.clone());
        let msg = match AIService::groq_chat(&convo, tools_arg).await {
            Ok(m) => m,
            Err(e) => {
                // Groq rate-limited/down → Gemini, but keep tool-calling alive:
                // gemini_chat returns the same message shape, so the loop below
                // runs its tool_calls just like Groq's. Only if Gemini also fails
                // do we drop to the tool-less single-shot text chain.
                log_warn!(
                    "Groq chat failed ({}); falling back to Gemini (with tools)",
                    e
                );
                match AIService::gemini_chat(&convo, tools_arg).await {
                    Ok(m) => m,
                    Err(ge) => {
                        log_err!("Gemini chat fallback also failed: {}", ge);
                        // Pass the WHOLE conversation so the text fallback keeps
                        // context, not just the bare last message.
                        let (_ok, resp) =
                            AIService::send_request(&fallback_prompt(&messages)).await;
                        final_content = resp;
                        break;
                    }
                }
            }
        };

        let structured = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        let content = msg["content"].as_str().unwrap_or("");

        // Normal structured tool calls, or — if none — a tool call the model
        // wrote as plain text (a known llama quirk we recover instead of
        // leaking `<web_search>{…}</web_search>` to the user).
        let (assistant_msg, tool_calls) = if !structured.is_empty() {
            (msg.clone(), structured)
        } else if let Some(recovered) =
            crate::ai::recover_inline_tool_call(content, tools::TOOL_NAMES)
        {
            log_warn!("Recovered inline tool call from assistant content");
            let calls = recovered["tool_calls"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            (recovered, calls)
        } else {
            final_content = content.to_string();
            break;
        };

        // Keep the assistant message (with its tool_calls) in the transcript,
        // then answer each call with a `tool` message.
        messages.push(assistant_msg);
        for call in &tool_calls {
            let id = call["id"].as_str().unwrap_or("");
            let name = call["function"]["name"].as_str().unwrap_or("");
            let args_str = call["function"]["arguments"].as_str().unwrap_or("{}");
            let args: Value = serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));
            log_info!("[AI tool] {} args={}", name, args_str);
            let result = tools::dispatch(name, &args, &tool_ctx).await;
            messages.push(json!({
                "role": "tool",
                "tool_call_id": id,
                "name": name,
                "content": result,
            }));
        }
    }

    // Safety net: strip any tool-call fragment the model narrated instead of
    // emitting structurally (so `<function/web_search={…}>` never reaches the
    // user), then fall back to a friendly message if nothing readable is left.
    final_content = crate::ai::strip_tool_artifacts(&final_content, tools::TOOL_NAMES);
    if final_content.trim().is_empty() {
        final_content = "Hmm, aku belum bisa menjawab itu sekarang 😅".to_string();
    }
    let final_content = AIService::format_response(&final_content);

    // Persist this exchange, then refresh the persona notes in the background.
    {
        let (g, u, name) = (
            guild_id.to_string(),
            user_id.to_string(),
            username.to_string(),
        );
        let (um, ac) = (user_message.to_string(), final_content.clone());
        let existing = persona.clone();
        let _ = tokio::task::spawn_blocking({
            let (g, u, um, ac) = (g.clone(), u.clone(), um.clone(), ac.clone());
            move || {
                memory::append_turn(&g, &u, "user", &um);
                memory::append_turn(&g, &u, "assistant", &ac);
            }
        })
        .await;
        spawn_detached(update_persona(g, u, name, um, ac, existing));
    }

    final_content
}

/// Merge the latest exchange into the member's persona notes (background task).
async fn update_persona(
    guild_id: String,
    user_id: String,
    username: String,
    user_message: String,
    assistant_reply: String,
    existing: Option<String>,
) {
    let prompt = format!(
        "Perbarui catatan singkat tentang member Discord '{}'. Gabungkan catatan lama \
         dengan info baru dari percakapan. Simpan HANYA fakta yang berguna & tahan lama \
         (preferensi, minat, gaya bicara, hal penting). Maksimal 8 poin bullet, ringkas, \
         Bahasa Indonesia. Keluarkan HANYA catatannya, tanpa basa-basi.\n\n\
         Catatan lama:\n{}\n\nPercakapan baru:\nUser: {}\nAsisten: {}",
        username,
        existing.as_deref().unwrap_or("(belum ada)"),
        user_message,
        assistant_reply,
    );
    let (ok, notes) = AIService::send_request(&prompt).await;
    if !ok {
        return;
    }
    let notes = notes.trim();
    if notes.is_empty() {
        return;
    }
    let notes = notes.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        memory::save_persona(&guild_id, &user_id, &username, &notes)
    })
    .await;
}
