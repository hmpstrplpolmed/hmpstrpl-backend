//! Live, manually-run test for the **Gemini function-calling fallback**.
//!
//! When Groq hits its daily token limit, the bot falls back to Gemini but must
//! keep tool-calling alive (so `web_search` still runs instead of the model
//! stalling). The risky, un-unit-testable part is the *live wire contract*:
//! does Gemini accept our request shape (`system_instruction`,
//! `function_declarations`, a `functionResponse` turn with role `user`) and
//! reply with a `functionCall` we parse correctly? This exercises exactly that,
//! and runs the **real** `rag::searcher` (included via `#[path]`) as the tool —
//! so the loop you see here mirrors production.
//!
//! Needs a Gemini API key (from `.env` `GEMINI_API_KEY[_2/_3]` or the process
//! env) and network access. Run:
//!
//!     cargo run --example gemini_tool_test
//!     cargo run --example gemini_tool_test -- "kurs dolar hari ini"
//!
//! Steps printed:
//!   1) Turn 1: send the question + tool declaration → expect a `functionCall`.
//!   2) Run the real web search for the requested query.
//!   3) Turn 2: send the tool result back → expect a grounded text answer.

use serde_json::{Value, json};

// Stand-in logging so the included source modules compile outside the main crate.
#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => { println!("[INFO] {}", format!($($arg)*)) };
}
#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => { println!("[WARN] {}", format!($($arg)*)) };
}
#[macro_export]
macro_rules! log_err {
    ($($arg:tt)*) => { eprintln!("[ERR ] {}", format!($($arg)*)) };
}

// Pull in the real search source so the tool step is the exact production code.
#[path = "../src/rag/dns.rs"]
pub mod dns_src;
#[path = "../src/rag/searcher.rs"]
pub mod searcher_src;
mod rag {
    pub use crate::dns_src as dns;
    pub use crate::searcher_src as searcher;
}

const MODEL: &str = "gemini-2.5-flash";

#[tokio::main]
async fn main() {
    let query = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let question = if query.trim().is_empty() {
        "Berapa nilai tukar rupiah ke dolar AS hari ini?".to_string()
    } else {
        query
    };

    let Some(key) = gemini_key() else {
        eprintln!("[ERR ] Tidak ada GEMINI_API_KEY (cek .env atau env var GEMINI_API_KEY/_2/_3).");
        std::process::exit(1);
    };

    // The web_search tool declaration — mirrors `tools::specs()` / the shape
    // `to_gemini_body()` emits for Gemini.
    let tools = json!([{
        "function_declarations": [{
            "name": "web_search",
            "description": "Cari informasi terkini di internet lewat search engine. \
                            Pakai untuk fakta terbaru, berita, harga, atau hal yang tidak pasti.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Kata kunci pencarian" }
                },
                "required": ["query"]
            }
        }]
    }]);
    let system = json!({ "parts": [{ "text":
        "Kamu Nixie, asisten Discord. Kalau butuh data terbaru, WAJIB pakai tool \
         web_search; jangan mengarang. Setelah dapat hasil, jawab ringkas dan sebut sumbernya." }]
    });

    // Conversation grows across the two turns.
    let mut contents: Vec<Value> = vec![json!({
        "role": "user",
        "parts": [{ "text": question }],
    })];

    println!("=== Turn 1: kirim pertanyaan + deklarasi tool ===");
    println!("  Q: {question}\n");
    let body = json!({ "system_instruction": system, "tools": tools, "contents": contents });
    let v = match generate(&key, &body).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[ERR ] Turn 1 gagal: {e}");
            std::process::exit(1);
        }
    };

    // Find a functionCall part in the reply.
    let parts = v["candidates"][0]["content"]["parts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let call = parts.iter().find_map(|p| p.get("functionCall"));
    let Some(call) = call else {
        let text: String = parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("");
        eprintln!(
            "[WARN] Gemini TIDAK memanggil tool. Ini artinya function-calling belum \
             kepakai (model jawab langsung). Balasan:\n{text}"
        );
        std::process::exit(2);
    };

    let call_name = call["name"].as_str().unwrap_or("");
    let call_args = call["args"].clone();
    println!("  ✓ Gemini memanggil tool: {call_name}({call_args})\n");
    if call_name != "web_search" {
        eprintln!("[ERR ] Tool tak dikenal: {call_name}");
        std::process::exit(1);
    }

    // Step 2: run the REAL searcher with the model's query.
    let search_query = call_args["query"].as_str().unwrap_or("").to_string();
    println!("=== Turn 2: jalankan web_search asli ===");
    println!("  query dari model: {search_query}\n");
    let tool_result = rag::searcher::search(&search_query).await;
    let preview: String = tool_result.chars().take(300).collect();
    println!("  hasil (300 char pertama): {preview}\n");

    // Feed the result back: model's functionCall turn, then our functionResponse.
    let response_obj: Value = serde_json::from_str(&tool_result)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "result": tool_result }));
    contents.push(json!({
        "role": "model",
        "parts": [{ "functionCall": { "name": call_name, "args": call_args } }],
    }));
    contents.push(json!({
        "role": "user",
        "parts": [{ "functionResponse": { "name": call_name, "response": response_obj } }],
    }));

    let body2 = json!({ "system_instruction": system, "tools": tools, "contents": contents });
    let v2 = match generate(&key, &body2).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[ERR ] Turn 2 gagal: {e}");
            std::process::exit(1);
        }
    };
    let answer: String = v2["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|ps| {
            ps.iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();

    println!("=== Jawaban akhir Gemini (grounded ke hasil search) ===");
    if answer.trim().is_empty() {
        eprintln!("[ERR ] Turn 2 balik kosong — cek format functionResponse.");
        std::process::exit(1);
    }
    println!("{answer}");
    println!("\n✅ Wire-format function-calling Gemini OK end-to-end.");
}

/// One `generateContent` POST. Returns the parsed JSON or an error string
/// (including the HTTP status + body when the API rejects the request).
async fn generate(api_key: &str, body: &Value) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
        MODEL, api_key
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(body)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad JSON: {e}"))?;
    if let Some(m) = v["error"]["message"].as_str() {
        return Err(m.to_string());
    }
    Ok(v)
}

/// Load a Gemini key: process env wins (GEMINI_API_KEY, then _2/_3), else parse
/// the `.env` file for the same names. Mirrors `config`'s precedence.
fn gemini_key() -> Option<String> {
    let names = ["GEMINI_API_KEY", "GEMINI_API_KEY_2", "GEMINI_API_KEY_3"];
    for n in names {
        if let Ok(v) = std::env::var(n) {
            if !v.trim().is_empty() {
                return Some(v);
            }
        }
    }
    let content = std::fs::read_to_string(".env").ok()?;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, val)) = line.split_once('=') {
            if names.contains(&k.trim()) {
                let val = val.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}
