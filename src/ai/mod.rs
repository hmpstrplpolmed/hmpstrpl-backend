pub mod attachments;
pub mod chat;
pub mod extract;
pub mod memory;
pub mod tools;

use crate::{config, log_err, log_info, log_warn};
use serde_json::{Value, json};
use std::time::Duration;

/// Shared HTTP timeout for AI provider requests. Kept well under Discord's
/// 15-minute deferred-response window but long enough for slow generations.
const AI_TIMEOUT: Duration = Duration::from_secs(30);

/// Multimodal model for image/file attachments (primary), with a Gemini fallback.
const GEMMA_VISION_MODEL: &str = "gemma-4-31b-it";
const GEMINI_VISION_MODEL: &str = "gemini-2.5-flash";

/// Text-generation fallback chain, in priority order:
///   1–4. Groq `llama-3.3-70b-versatile` — keys #1–#4 in turn (tool-capable)
///   5.   Gemini `gemini-2.5-flash`
///   6.   Gemma `gemma-4-31b-it`
///   7–10. Groq `llama-3.1-8b-instant` — keys #1–#4 in turn
const GROQ_PRIMARY_MODEL: &str = "llama-3.3-70b-versatile";
const GROQ_FAST_MODEL: &str = "llama-3.1-8b-instant";
const GEMINI_TEXT_MODEL: &str = "gemini-2.5-flash";
const GEMMA_TEXT_MODEL: &str = "gemma-4-31b-it";

/// Configured Groq API keys in priority order, skipping any that are empty.
fn groq_keys() -> Vec<&'static str> {
    [
        config::groq_api_key(),
        config::groq_api_key_2(),
        config::groq_api_key_3(),
        config::groq_api_key_4(),
    ]
    .into_iter()
    .filter(|k| !k.is_empty())
    .collect()
}

/// Configured Gemini/Gemma API keys in priority order (same Google API),
/// skipping any that are empty.
fn gemini_keys() -> Vec<&'static str> {
    [
        config::gemini_api_key(),
        config::gemini_api_key_2(),
        config::gemini_api_key_3(),
    ]
    .into_iter()
    .filter(|k| !k.is_empty())
    .collect()
}

/// Current date & time in WIB (Asia/Jakarta, UTC+7) as a human string like
/// `Kamis, 9 Juli 2026, 12.56 WIB`. Computed from the system clock without any
/// date crate (keeps the static-musl build dependency-light). WIB has no DST, so
/// a fixed +7h offset is exact.
pub fn now_wib() -> String {
    const WIB_OFFSET: i64 = 7 * 3600;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + WIB_OFFSET;

    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (hh, mm) = (tod / 3600, (tod % 3600) / 60);

    // Weekday: Unix day 0 (1970-01-01) was a Thursday. 0 = Minggu (Sunday).
    const HARI: [&str; 7] = [
        "Minggu", "Senin", "Selasa", "Rabu", "Kamis", "Jumat", "Sabtu",
    ];
    let hari = HARI[((days + 4).rem_euclid(7)) as usize];

    // Civil date from days since epoch (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }

    const BULAN: [&str; 12] = [
        "Januari",
        "Februari",
        "Maret",
        "April",
        "Mei",
        "Juni",
        "Juli",
        "Agustus",
        "September",
        "Oktober",
        "November",
        "Desember",
    ];
    format!(
        "{}, {} {} {}, {:02}.{:02} WIB",
        hari,
        day,
        BULAN[(month - 1) as usize],
        year,
        hh,
        mm
    )
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(AI_TIMEOUT)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))
}

/// Extract the first balanced `{ ... }` JSON object from `s` (must start at or
/// contain a `{`). Returns the object slice, validated as JSON.
fn first_json_object(s: &str) -> Option<String> {
    let brace = s.find('{')?;
    let slice = &s[brace..];
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in slice.char_indices() {
        if in_str {
            match ch {
                '\\' if !esc => esc = true,
                '"' if !esc => in_str = false,
                _ => esc = false,
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let obj = &slice[..=i];
                    serde_json::from_str::<Value>(obj).ok()?;
                    return Some(obj.to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// If `s` starts with a tool `name` written as a paren call — `name("arg")`,
/// `name('arg')`, `name(arg)`, or `name()` — return `(byte_index_just_past_the
/// _closing_paren, inner_arg_text)`. Quote-aware so a `)` inside the argument
/// doesn't end the call early. Returns `None` if `s` isn't such a call.
fn paren_call_span(s: &str, name: &str) -> Option<(usize, String)> {
    let rest = s.strip_prefix(name)?;
    let lead_ws = rest.len() - rest.trim_start().len();
    let body = &rest[lead_ws..];
    if !body.starts_with('(') {
        return None;
    }
    let bytes = body.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let end = name.len() + lead_ws + i + 1;
                        return Some((end, body[1..i].trim().to_string()));
                    }
                }
                _ => {}
            },
        }
    }
    None
}

/// Strip one layer of matching surrounding quotes (single or double) from a
/// paren-call argument, leaving `foo` from `"foo"` / `'foo'`.
fn unquote(s: &str) -> &str {
    let t = s.trim();
    let b = t.as_bytes();
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[b.len() - 1] == b[0] {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

/// Convert an OpenAI-style `messages` array (+ optional OpenAI `tools`) into a
/// Gemini `generateContent` request body **with function calling**. This lets
/// the Gemini fallback drive the exact same tool loop as Groq. Mapping:
///   * `system`            → `system_instruction`
///   * `user`              → content role `user`  (text part)
///   * `assistant` text    → content role `model` (text part)
///   * `assistant` w/calls → content role `model` (`functionCall` parts)
///   * `tool` result       → content role `user`  (`functionResponse` part)
fn to_gemini_body(messages: &Value, tools: Option<&Value>) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    let mut system = String::new();

    for m in messages.as_array().into_iter().flatten() {
        match m["role"].as_str().unwrap_or("") {
            "system" => {
                if let Some(t) = m["content"].as_str() {
                    if !system.is_empty() {
                        system.push_str("\n\n");
                    }
                    system.push_str(t);
                }
            }
            "user" => contents.push(json!({
                "role": "user",
                "parts": [{ "text": m["content"].as_str().unwrap_or("") }],
            })),
            "assistant" => {
                if let Some(calls) = m["tool_calls"].as_array() {
                    let parts: Vec<Value> = calls
                        .iter()
                        .map(|c| {
                            let name = c["function"]["name"].as_str().unwrap_or("");
                            let args: Value = c["function"]["arguments"]
                                .as_str()
                                .and_then(|s| serde_json::from_str(s).ok())
                                .unwrap_or_else(|| json!({}));
                            json!({ "functionCall": { "name": name, "args": args } })
                        })
                        .collect();
                    contents.push(json!({ "role": "model", "parts": parts }));
                } else if let Some(t) = m["content"].as_str() {
                    contents.push(json!({ "role": "model", "parts": [{ "text": t }] }));
                }
            }
            "tool" => {
                let name = m["name"].as_str().unwrap_or("");
                let raw = m["content"].as_str().unwrap_or("");
                // Gemini requires `response` to be a JSON object; wrap plain text.
                let response = serde_json::from_str::<Value>(raw)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({ "result": raw }));
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "functionResponse": { "name": name, "response": response } }],
                }));
            }
            _ => {}
        }
    }

    let mut body = json!({ "contents": contents });
    if !system.is_empty() {
        body["system_instruction"] = json!({ "parts": [{ "text": system }] });
    }
    if let Some(t) = tools {
        let decls: Vec<Value> = t
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|spec| {
                let f = &spec["function"];
                let name = f["name"].as_str()?;
                let mut d = json!({
                    "name": name,
                    "description": f["description"].as_str().unwrap_or(""),
                });
                // Include `parameters` only when there are real properties —
                // Gemini rejects an OBJECT schema with an empty `properties`.
                let has_props = f["parameters"]["properties"]
                    .as_object()
                    .is_some_and(|o| !o.is_empty());
                if has_props {
                    d["parameters"] = f["parameters"].clone();
                }
                Some(d)
            })
            .collect();
        body["tools"] = json!([{ "function_declarations": decls }]);
    }
    body
}

/// Build a synthesized assistant message carrying one tool call.
fn synth_tool_msg(name: &str, args: &str) -> Value {
    json!({
        "role": "assistant",
        "tool_calls": [{
            "id": "recovered_0",
            "type": "function",
            "function": { "name": name, "arguments": args }
        }]
    })
}

/// Recover a tool call from Groq's `failed_generation` text (the `<function=…>`
/// form llama emits when its tool call is rejected with `tool_use_failed`).
fn recover_tool_call(failed: &str) -> Option<Value> {
    let start = failed.find("<function=")? + "<function=".len();
    let rest = &failed[start..];
    // The name is only identifier chars; llama glues separators straight onto
    // it (`<function=web_search={…}>`), so stopping at "whitespace or { or >"
    // would keep a trailing `=` and make the name unrecognisable downstream.
    let name_end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    if name.is_empty() {
        return None;
    }
    let args = first_json_object(rest)?;
    Some(synth_tool_msg(name, &args))
}

/// Detect a tool call that llama emitted as plain **content** instead of a
/// structured `tool_calls`. Covers every malformed shape we've seen it produce:
///   * `<function=web_search {…}>`
///   * `<function=web_search>{…}</function>`
///   * `<function/web_search={…}></function>`
///   * `<web_search>{…}</web_search>`
///   * bare `web_search({…})` / `web_search {…}`
///   * paren-call with a bare string arg: `web_search("kata kunci")`
/// Only recognises the given known tool names. Returns a synthesized assistant
/// message, or `None` if the text is a normal reply.
pub fn recover_inline_tool_call(text: &str, tool_names: &[&str]) -> Option<Value> {
    // Cheap gate: a normal reply won't carry a tool-call marker. This avoids
    // treating a message that merely *mentions* a tool name as a call.
    let has_marker = text.contains("<function")
        || tool_names.iter().any(|n| {
            text.contains(&format!("<{}", n))
                || text.contains(&format!("{}=", n))
                || text.contains(&format!("{}(", n))
                || text.contains(&format!("\"{}\"", n))
        });
    if !has_marker {
        return None;
    }

    // Locate the earliest known tool name, then take the first JSON object that
    // follows it — independent of the exact tag syntax wrapping it.
    let (name_pos, name) = tool_names
        .iter()
        .filter_map(|n| text.find(n).map(|pos| (pos, *n)))
        .min_by_key(|(pos, _)| *pos)?;
    let after = &text[name_pos..];

    // Prefer a JSON object body if one follows the name (`web_search({…})`).
    if let Some(args) = first_json_object(after) {
        return Some(synth_tool_msg(name, &args));
    }
    // Otherwise a paren call with a bare string arg (`web_search("kata kunci")`).
    // The only arg-taking tools use a single `query` param, so map the string to
    // it; a no-arg call (`read_pdf()`) synthesizes empty arguments.
    if let Some((_, inner)) = paren_call_span(after, name) {
        let val = unquote(&inner);
        let args = if val.is_empty() {
            "{}".to_string()
        } else {
            json!({ "query": val }).to_string()
        };
        return Some(synth_tool_msg(name, &args));
    }
    None
}

/// Remove any leftover inline tool-call artifact from text meant for the user,
/// e.g. a stray `<function/web_search={…}></function>` the model narrated. Only
/// touches recognised tool-call fragments; ordinary `<...>` text is left alone.
pub fn strip_tool_artifacts(text: &str, tool_names: &[&str]) -> String {
    let mut out = text.to_string();
    // Drop `<function…>` … optional `</function>` wrappers.
    strip_tag_family(&mut out, "<function", "</function>");
    // Drop `<tool>…</tool>` / self-closing tool-named tags.
    for name in tool_names {
        strip_tag_family(&mut out, &format!("<{}", name), &format!("</{}>", name));
    }
    // Drop paren-call artifacts the model narrated: `web_search("…")`.
    for name in tool_names {
        strip_paren_calls(&mut out, name);
    }
    // Collapse whitespace left behind so we don't ship blank lines.
    out.trim().to_string()
}

/// Split a model reply into `(user-facing answer, hidden reasoning)`. Reasoning
/// is anything inside `<think>…</think>` / `<thinking>…</thinking>` blocks
/// (fallback prompts ask the model to put its thinking there), plus any draft
/// scaffolding like `Draft 1:` / `Draft 2 (Better):` before the last drafted
/// answer. The reasoning is returned instead of dropped so callers can log it
/// for debugging without ever showing it to the user.
pub fn split_reasoning(text: &str) -> (String, String) {
    let mut out = text.to_string();
    let mut reasoning = String::new();
    for (open, close) in [("<think>", "</think>"), ("<thinking>", "</thinking>")] {
        extract_paired(&mut out, open, close, &mut reasoning);
    }
    // If the model laid out labelled drafts, the real answer is the last one;
    // everything before it is scaffolding.
    if let Some(pos) = last_draft_pos(&out) {
        let answer = out[pos..].trim().to_string();
        if !answer.is_empty() {
            push_reasoning(&mut reasoning, out[..pos].trim());
            return (answer, reasoning);
        }
    }
    (out.trim().to_string(), reasoning)
}

/// Log reasoning that was stripped from a user-facing reply, truncated so a
/// rambling model can't flood the log.
fn log_reasoning(model: &str, reasoning: &str) {
    let reasoning = reasoning.trim();
    if reasoning.is_empty() {
        return;
    }
    const MAX_CHARS: usize = 1500;
    let mut shown: String = reasoning.chars().take(MAX_CHARS).collect();
    if shown.len() < reasoning.len() {
        shown.push('…');
    }
    log_info!("[AI thinking][{}] {}", model, shown);
}

/// Byte offset just past the final `Draft N:` / `Draft N (label):` marker, if
/// the reply contains any such markers (case-insensitive on "draft").
fn last_draft_pos(s: &str) -> Option<usize> {
    let lower = s.to_lowercase();
    let mut from = 0usize;
    let mut last: Option<usize> = None;
    while let Some(rel) = lower[from..].find("draft ") {
        let idx = from + rel;
        // Require a ':' shortly after "Draft " to look like a label.
        if let Some(colon_rel) = s[idx..].find(':') {
            if colon_rel <= 24 {
                last = Some(idx + colon_rel + 1);
            }
        }
        from = idx + "draft ".len();
    }
    last
}

/// Remove `open…close` spans from `s`, appending their bodies to `reasoning`.
fn extract_paired(s: &mut String, open: &str, close: &str, reasoning: &mut String) {
    while let Some(start) = s.find(open) {
        let (body_end, end) = match s[start..].find(close) {
            Some(rel) => (start + rel, start + rel + close.len()),
            None => (s.len(), s.len()), // unterminated: drop to the end
        };
        push_reasoning(reasoning, s[start + open.len()..body_end].trim());
        s.replace_range(start..end, "");
    }
}

/// Append a chunk of extracted reasoning, blank-line-separated.
fn push_reasoning(reasoning: &mut String, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    if !reasoning.is_empty() {
        reasoning.push_str("\n\n");
    }
    reasoning.push_str(chunk);
}

/// Remove every `open … >` span from `s`, extending through a matching close tag
/// when one immediately follows.
fn strip_tag_family(s: &mut String, open: &str, close: &str) {
    while let Some(start) = s.find(open) {
        // End of the opening tag.
        let tag_end = match s[start..].find('>') {
            Some(rel) => start + rel + 1,
            None => s.len(),
        };
        // Consume a trailing close tag if it follows shortly after (a JSON body
        // between open and close), but never swallow a large span of real text.
        const MAX_BODY: usize = 512;
        let end = match s[tag_end..].find(close) {
            Some(rel) if rel <= MAX_BODY => tag_end + rel + close.len(),
            _ => tag_end,
        };
        s.replace_range(start..end, "");
    }
}

/// Remove every paren-call artifact `name( … )` for tool `name` from `s`, e.g.
/// a narrated `web_search("kata kunci")`. Only removes spans that are genuinely
/// `name(` immediately (name directly followed by optional space then `(`), so a
/// bare mention of the tool name in prose is left untouched.
fn strip_paren_calls(s: &mut String, name: &str) {
    let mut from = 0;
    while let Some(rel) = s[from..].find(name) {
        let start = from + rel;
        match paren_call_span(&s[start..], name) {
            Some((end_rel, _)) => {
                s.replace_range(start..start + end_rel, "");
                from = start;
            }
            None => from = start + name.len(),
        }
    }
}

pub struct AIService;

impl AIService {
    fn split_response(response: &str) -> Vec<String> {
        let max = 1900usize;
        if response.len() <= max {
            return vec![response.to_string()];
        }
        let mut chunks = Vec::new();
        let mut start = 0;
        while start < response.len() {
            let end = (start + max).min(response.len());
            if end < response.len() {
                if let Some(break_pos) = response[start..end].rfind("\n\n") {
                    chunks.push(response[start..start + break_pos].trim().to_string());
                    start += break_pos + 2;
                } else if let Some(break_pos) = response[start..end].rfind(". ") {
                    chunks.push(response[start..start + break_pos + 1].trim().to_string());
                    start += break_pos + 2;
                } else {
                    chunks.push(response[start..end].trim().to_string());
                    start = end;
                }
            } else {
                chunks.push(response[start..].trim().to_string());
                break;
            }
        }
        chunks.retain(|c| !c.is_empty());
        chunks
    }

    pub fn format_response(response: &str) -> String {
        response.trim().replace("**", "").replace("***", "**")
    }

    /// Low-level Groq chat completion supporting tool-calling. `messages` is the
    /// full OpenAI-style array; when `tools` is given the model may return
    /// `tool_calls`. Tries the primary model against each configured Groq key in
    /// order (key #1 → #4), so a rate-limited key falls through to the next.
    /// Returns the raw assistant `message` object (`content` and/or `tool_calls`).
    pub async fn groq_chat(messages: &Value, tools: Option<&Value>) -> Result<Value, String> {
        let keys = groq_keys();
        if keys.is_empty() {
            return Err("GROQ_API_KEY not configured".into());
        }
        let mut last_err = String::new();
        for (i, key) in keys.iter().enumerate() {
            match Self::groq_chat_once(messages, tools, GROQ_PRIMARY_MODEL, key).await {
                Ok(msg) => return Ok(msg),
                Err(e) => {
                    log_warn!("Groq chat key #{} failed: {}", i + 1, e);
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    /// One Groq chat-completion attempt with an explicit model and API key.
    async fn groq_chat_once(
        messages: &Value,
        tools: Option<&Value>,
        model: &str,
        api_key: &str,
    ) -> Result<Value, String> {
        let client = http_client()?;
        let mut body = json!({
            "model": model,
            "messages": messages,
            "max_tokens": 1024,
            "temperature": 0.7,
        });
        if let Some(t) = tools {
            body["tools"] = t.clone();
            body["tool_choice"] = json!("auto");
        }
        let resp = client
            .post("https://api.groq.com/openai/v1/chat/completions")
            .header("Authorization", format!("Bearer {}", api_key))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Groq request failed: {}", e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read Groq response: {}", e))?;
        if !status.is_success() {
            // llama-on-Groq sometimes emits a tool call as malformed text and
            // Groq rejects it with `tool_use_failed`. Recover the intended call
            // from `failed_generation` so the tool still runs.
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v["error"]["code"] == "tool_use_failed" {
                    if let Some(fg) = v["error"]["failed_generation"].as_str() {
                        if let Some(msg) = recover_tool_call(fg) {
                            log_warn!("Recovered malformed tool call from Groq");
                            return Ok(msg);
                        }
                    }
                }
            }
            return Err(format!("Groq API error ({}): {}", status, text));
        }
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("JSON parse error: {}", e))?;
        let msg = &v["choices"][0]["message"];
        if msg.is_object() {
            Ok(msg.clone())
        } else {
            Err(format!("Groq: unexpected response shape: {}", text))
        }
    }

    /// Multimodal generation via a Google `generateContent` model, trying every
    /// configured Gemini/Gemma key in order until one succeeds. `images` are
    /// `(mime_type, base64_data)` pairs sent as `inline_data` parts.
    async fn gemini_generate(
        model: &str,
        prompt: &str,
        images: &[(String, String)],
    ) -> Result<String, String> {
        let keys = gemini_keys();
        if keys.is_empty() {
            return Err("GEMINI_API_KEY not configured".into());
        }
        let mut last_err = String::new();
        for (i, key) in keys.iter().enumerate() {
            match Self::gemini_generate_once(model, prompt, images, key).await {
                Ok(out) => return Ok(out),
                Err(e) => {
                    log_warn!("{} key #{} failed: {}", model, i + 1, e);
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    /// One `generateContent` attempt against `model` with an explicit API key.
    async fn gemini_generate_once(
        model: &str,
        prompt: &str,
        images: &[(String, String)],
        api_key: &str,
    ) -> Result<String, String> {
        let client = http_client()?;
        let mut parts = vec![json!({ "text": prompt })];
        for (mime, data) in images {
            parts.push(json!({ "inline_data": { "mime_type": mime, "data": data } }));
        }
        let body = json!({ "contents": [{ "parts": parts }] });
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            model, api_key
        );
        let resp = client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("{} request failed: {}", model, e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read {} response: {}", model, e))?;
        if !status.is_success() {
            return Err(format!("{} API error ({}): {}", model, status, text));
        }
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("JSON parse error: {}", e))?;
        if let Some(err_msg) = v["error"]["message"].as_str() {
            return Err(err_msg.to_string());
        }
        // Concatenate all text parts of the first candidate.
        let out: String = v["candidates"][0]["content"]["parts"]
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        if out.trim().is_empty() {
            Err(format!("{}: empty response", model))
        } else {
            Ok(out)
        }
    }

    /// Tool-calling chat via Gemini — the fallback used when Groq is rate-limited,
    /// so `web_search` & friends still run instead of the model stalling on a
    /// text-only provider. Takes the same OpenAI-style `messages`/`tools` as
    /// `groq_chat` and returns the same message shape (`content` and/or
    /// `tool_calls`), so `chat`'s loop drives it unchanged. Tries each Gemini key.
    pub async fn gemini_chat(messages: &Value, tools: Option<&Value>) -> Result<Value, String> {
        let keys = gemini_keys();
        if keys.is_empty() {
            return Err("GEMINI_API_KEY not configured".into());
        }
        let body = to_gemini_body(messages, tools);
        let mut last_err = String::new();
        for (i, key) in keys.iter().enumerate() {
            match Self::gemini_chat_once(&body, key).await {
                Ok(msg) => return Ok(msg),
                Err(e) => {
                    log_warn!("Gemini chat key #{} failed: {}", i + 1, e);
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    /// One Gemini `generateContent` call, parsing any `functionCall` parts into
    /// OpenAI-style `tool_calls` (or returning the text answer).
    async fn gemini_chat_once(body: &Value, api_key: &str) -> Result<Value, String> {
        let client = http_client()?;
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            GEMINI_TEXT_MODEL, api_key
        );
        let resp = client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| format!("Gemini request failed: {}", e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read Gemini response: {}", e))?;
        if !status.is_success() {
            return Err(format!("Gemini API error ({}): {}", status, text));
        }
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("JSON parse error: {}", e))?;
        if let Some(err_msg) = v["error"]["message"].as_str() {
            return Err(err_msg.to_string());
        }

        let parts = v["candidates"][0]["content"]["parts"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut tool_calls: Vec<Value> = Vec::new();
        let mut text_out = String::new();
        for (idx, p) in parts.iter().enumerate() {
            if let Some(fc) = p.get("functionCall") {
                tool_calls.push(json!({
                    "id": format!("gemini_{}", idx),
                    "type": "function",
                    "function": {
                        "name": fc["name"].as_str().unwrap_or(""),
                        // OpenAI shape expects `arguments` as a JSON *string*.
                        "arguments": fc["args"].to_string(),
                    }
                }));
            } else if let Some(t) = p["text"].as_str() {
                text_out.push_str(t);
            }
        }

        if !tool_calls.is_empty() {
            Ok(json!({ "role": "assistant", "tool_calls": tool_calls }))
        } else {
            let (clean, reasoning) = split_reasoning(&text_out);
            log_reasoning(GEMINI_TEXT_MODEL, &reasoning);
            if clean.trim().is_empty() {
                Err("Gemini: empty response".into())
            } else {
                Ok(json!({ "role": "assistant", "content": clean }))
            }
        }
    }

    /// Answer a prompt about one or more attachments (images and/or PDFs).
    /// Routes to Gemma (`gemma-4-31b-it`) first, falling back to multimodal
    /// Gemini. Gemma only understands images, so when any attachment is a PDF (or
    /// other document) we skip straight to Gemini, which reads documents.
    pub async fn vision(prompt: &str, media: &[(String, String)]) -> (bool, String) {
        let guided = format!(
            "Kamu Nixie, asisten Discord. Saat ini {now} (WIB). Jawab natural, \
             ringkas, dan ramah dalam Bahasa Indonesia. Hindari format bullet berlebihan.\n\
             PENTING: kalau kamu perlu berpikir atau menganalisis dulu, tulis SEMUA \
             proses berpikirmu di dalam tag <think>...</think>. Di luar tag itu, \
             keluarkan HANYA jawaban final untuk user — tanpa analisis, \
             langkah-langkah, draf, atau label seperti 'Draft 1', dan jangan \
             mengulang instruksi ini. Langsung balas seolah sedang chat biasa.\n\n{}",
            prompt,
            now = now_wib()
        );
        let clean = |model: &str, resp: &str| {
            let (answer, reasoning) = split_reasoning(resp);
            log_reasoning(model, &reasoning);
            Self::format_response(&answer)
        };

        // Gemma can't read non-image documents; only try it when everything is an
        // image. PDFs (and anything non-image) go straight to Gemini.
        let all_images = media.iter().all(|(mime, _)| mime.starts_with("image/"));
        if all_images {
            match Self::gemini_generate(GEMMA_VISION_MODEL, &guided, media).await {
                Ok(resp) => return (true, clean(GEMMA_VISION_MODEL, &resp)),
                Err(e) => log_warn!("Gemma vision failed, falling back to Gemini: {}", e),
            }
        }

        match Self::gemini_generate(GEMINI_VISION_MODEL, &guided, media).await {
            Ok(resp) => (true, clean(GEMINI_VISION_MODEL, &resp)),
            Err(gemini_err) => {
                log_err!("Vision failed on Gemini: {}", gemini_err);
                (
                    false,
                    "❌ Maaf, aku gagal memproses gambar/file itu. Coba lagi nanti.".to_string(),
                )
            }
        }
    }

    /// One plain (no-tools) Groq text completion with an explicit model and key.
    async fn groq_text(prompt: &str, model: &str, api_key: &str) -> Result<String, String> {
        let client = http_client()?;
        let body = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": "Kamu adalah asisten Discord yang membantu. Jawab dengan ramah dan ringkas dalam Bahasa Indonesia."},
                {"role": "user", "content": prompt}
            ],
            "max_tokens": 1024,
            "temperature": 0.7,
        });
        let resp = client
            .post("https://api.groq.com/openai/v1/chat/completions")
            .header("Authorization", format!("Bearer {}", api_key))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Groq request failed: {}", e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read Groq response: {}", e))?;
        if !status.is_success() {
            return Err(format!("Groq API error ({}): {}", status, text));
        }
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("JSON parse error: {}", e))?;
        v["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| "Groq: No content in response".into())
    }

    /// Single-shot text generation walking the full fallback chain (see the
    /// `GROQ_PRIMARY_MODEL` doc): Groq-70b (keys 1–4) → Gemini → Gemma →
    /// Groq-8b (keys 1–4). Returns `(true, reply)` from the first provider that
    /// answers, or `(false, apology)` if every provider failed.
    pub async fn send_request(prompt: &str) -> (bool, String) {
        let mut errors: Vec<String> = Vec::new();
        let keys = groq_keys();

        // 1–2: Groq primary (70b), each key.
        for (i, key) in keys.iter().enumerate() {
            match Self::groq_text(prompt, GROQ_PRIMARY_MODEL, key).await {
                Ok(r) => return (true, Self::format_response(&r)),
                Err(e) => errors.push(format!("groq-70b key#{}: {}", i + 1, e)),
            }
        }
        // 3–4: Gemini, then Gemma (both via Google generateContent, text-only).
        for model in [GEMINI_TEXT_MODEL, GEMMA_TEXT_MODEL] {
            match Self::gemini_generate(model, prompt, &[]).await {
                Ok(r) => {
                    let (answer, reasoning) = split_reasoning(&r);
                    log_reasoning(model, &reasoning);
                    return (true, Self::format_response(&answer));
                }
                Err(e) => errors.push(format!("{}: {}", model, e)),
            }
        }
        // 5–6: Groq fast (8b), each key.
        for (i, key) in keys.iter().enumerate() {
            match Self::groq_text(prompt, GROQ_FAST_MODEL, key).await {
                Ok(r) => return (true, Self::format_response(&r)),
                Err(e) => errors.push(format!("groq-8b key#{}: {}", i + 1, e)),
            }
        }

        log_err!("All AI providers failed: {}", errors.join(" | "));
        (
            false,
            "❌ Maaf, layanan AI sedang bermasalah. Coba lagi nanti.".to_string(),
        )
    }

    pub fn split_long_message(content: &str) -> Vec<String> {
        Self::split_response(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: &[&str] = &["search_music", "web_search"];

    fn recovered_query(text: &str) -> Option<String> {
        let v = recover_inline_tool_call(text, NAMES)?;
        let args = v["tool_calls"][0]["function"]["arguments"].as_str()?;
        let parsed: Value = serde_json::from_str(args).ok()?;
        Some(parsed["query"].as_str()?.to_string())
    }

    #[test]
    fn recovers_all_malformed_shapes() {
        let cases = [
            r#"<function/web_search={"query": "Re:Zero"}></function>"#,
            r#"<function=web_search {"query": "Re:Zero"}>"#,
            r#"<function=web_search>{"query": "Re:Zero"}</function>"#,
            r#"<web_search>{"query": "Re:Zero"}</web_search>"#,
            r#"web_search({"query": "Re:Zero"})"#,
            r#"web_search("Re:Zero")"#,
            r#"web_search('Re:Zero')"#,
            "Mencari info...\nweb_search(\"Re:Zero\")",
        ];
        for c in cases {
            assert_eq!(recovered_query(c).as_deref(), Some("Re:Zero"), "case: {c}");
        }
    }

    #[test]
    fn ignores_plain_reply() {
        assert!(
            recover_inline_tool_call("Aku bisa pakai web_search kalau perlu.", NAMES).is_none()
        );
        assert!(recover_inline_tool_call("Halo, apa kabar?", NAMES).is_none());
    }

    #[test]
    fn strips_leaked_artifact() {
        let leaked = r#"Oke sebentar <function/web_search={"query": "x"}></function> ya"#;
        assert_eq!(strip_tool_artifacts(leaked, NAMES), "Oke sebentar  ya");
    }

    #[test]
    fn strips_leaked_paren_call() {
        // The shape from the wild: narration followed by a bare paren call.
        let leaked = "Mencari info terkini ya!\nweb_search(\"kondisi ekonomi indonesia\")";
        assert_eq!(
            strip_tool_artifacts(leaked, NAMES),
            "Mencari info terkini ya!"
        );
        // A paren call sitting mid-sentence is removed without eating the prose.
        let mid = r#"pakai web_search("harga emas") buat cek"#;
        assert_eq!(strip_tool_artifacts(mid, NAMES), "pakai  buat cek");
    }

    #[test]
    fn gemini_body_maps_roles_tools_and_results() {
        let messages = json!([
            { "role": "system", "content": "Kamu Nixie." },
            { "role": "user", "content": "kurs dolar?" },
            { "role": "assistant", "tool_calls": [{
                "id": "x", "type": "function",
                "function": { "name": "web_search", "arguments": "{\"query\":\"kurs\"}" }
            }]},
            { "role": "tool", "name": "web_search", "content": "{\"results\":[]}" },
        ]);
        let tools = json!([
            { "type": "function", "function": {
                "name": "web_search", "description": "cari",
                "parameters": { "type": "object", "properties": {
                    "query": { "type": "string" } }, "required": ["query"] }
            }},
            { "type": "function", "function": {
                "name": "read_pdf", "description": "baca pdf",
                "parameters": { "type": "object", "properties": {}, "required": [] }
            }},
        ]);
        let body = to_gemini_body(&messages, Some(&tools));

        // System prompt is lifted out of contents.
        assert_eq!(
            body["system_instruction"]["parts"][0]["text"],
            "Kamu Nixie."
        );
        let contents = body["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3); // user, model(functionCall), user(functionResponse)
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(
            contents[1]["parts"][0]["functionCall"]["args"]["query"],
            "kurs"
        );
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["name"],
            "web_search"
        );
        // web_search keeps its parameters; read_pdf (empty props) omits them.
        let decls = body["tools"][0]["function_declarations"]
            .as_array()
            .unwrap();
        assert!(decls[0]["parameters"].is_object());
        assert!(decls[1]["parameters"].is_null());
    }

    #[test]
    fn recovers_failed_generation_name_with_glued_separator() {
        // Exact shape from production: llama glues `=` between name and args,
        // which must not end up as part of the tool name.
        let fg = r#"<function=web_search={"query": "10 rekomendasi anime isekai terbaru"}>"#;
        let msg = recover_tool_call(fg).unwrap();
        assert_eq!(msg["tool_calls"][0]["function"]["name"], "web_search");
        let args: Value = serde_json::from_str(
            msg["tool_calls"][0]["function"]["arguments"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(args["query"], "10 rekomendasi anime isekai terbaru");
    }

    #[test]
    fn strips_think_blocks() {
        let t = "<think>user wants X, plan...</think>Halo! Ini jawabannya.";
        assert_eq!(split_reasoning(t).0, "Halo! Ini jawabannya.");
    }

    #[test]
    fn keeps_last_draft_only() {
        let t = "Analisis: bla bla.\nDraft 1 (Too formal): Halo saya...\n\
                 Draft 2 (Better): Hehe, bukan Llama 3 biasa kok.";
        assert_eq!(split_reasoning(t).0, "Hehe, bukan Llama 3 biasa kok.");
    }

    #[test]
    fn plain_reply_untouched_by_reasoning_strip() {
        let t = "Hehe, bukan Llama 3 biasa kok. Ini Llama 3.3 70B.";
        assert_eq!(split_reasoning(t).0, t);
    }

    #[test]
    fn split_reasoning_returns_think_body_for_logging() {
        let t =
            "<think>user tanya DLsite, jelaskan singkat</think>DLsite itu platform digital Jepang.";
        let (answer, reasoning) = split_reasoning(t);
        assert_eq!(answer, "DLsite itu platform digital Jepang.");
        assert_eq!(reasoning, "user tanya DLsite, jelaskan singkat");
    }

    #[test]
    fn split_reasoning_collects_drafts_and_unterminated_think() {
        // Unterminated <think> drops to end of string; draft scaffolding before
        // the last draft is reasoning too.
        let t = "Analisis dulu.\nDraft 1: kaku.\nDraft 2 (Better): Santai aja kok.";
        let (answer, reasoning) = split_reasoning(t);
        assert_eq!(answer, "Santai aja kok.");
        assert!(reasoning.contains("Analisis dulu."));
        assert!(reasoning.contains("Draft 1: kaku."));

        let (answer, reasoning) = split_reasoning("Oke!<think>mikir tanpa penutup");
        assert_eq!(answer, "Oke!");
        assert_eq!(reasoning, "mikir tanpa penutup");
    }

    #[test]
    fn now_wib_has_expected_shape() {
        // Smoke test: real clock, so just assert the format/labels are sane.
        let s = now_wib();
        assert!(s.ends_with(" WIB"), "got: {s}");
        assert!(s.contains(", "), "got: {s}");
        // Contains a valid Indonesian month name.
        assert!(
            [
                "Januari",
                "Februari",
                "Maret",
                "April",
                "Mei",
                "Juni",
                "Juli",
                "Agustus",
                "September",
                "Oktober",
                "November",
                "Desember"
            ]
            .iter()
            .any(|m| s.contains(m)),
            "no month in: {s}"
        );
    }
}
