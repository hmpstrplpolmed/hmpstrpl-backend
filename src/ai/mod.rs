pub mod chat;
pub mod memory;
pub mod tools;

use crate::{config, log_err, log_warn};
use serde_json::{Value, json};
use std::time::Duration;

/// Shared HTTP timeout for AI provider requests. Kept well under Discord's
/// 15-minute deferred-response window but long enough for slow generations.
const AI_TIMEOUT: Duration = Duration::from_secs(30);

/// Multimodal model for image/file attachments (primary), with a Gemini fallback.
const GEMMA_VISION_MODEL: &str = "gemma-4-31b-it";
const GEMINI_VISION_MODEL: &str = "gemini-2.5-flash";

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
    let name_end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '{')?;
    let name = rest[..name_end].trim().trim_end_matches('>');
    if name.is_empty() {
        return None;
    }
    let args = first_json_object(rest)?;
    Some(synth_tool_msg(name, &args))
}

/// Detect a tool call that llama emitted as plain **content** instead of a
/// structured `tool_calls` (e.g. `<web_search>{"query":"x"}</web_search>` or
/// `<function=web_search {…}>`). Only recognises the given known tool names.
/// Returns a synthesized assistant message, or `None` if the text is a normal
/// reply.
pub fn recover_inline_tool_call(text: &str, tool_names: &[&str]) -> Option<Value> {
    // `<function=NAME …{json}…>` form.
    if text.contains("<function=") {
        if let Some(v) = recover_tool_call(text) {
            return Some(v);
        }
    }
    // `<NAME …>{json}…` form, tag named after the tool itself.
    for name in tool_names {
        if let Some(pos) = text.find(&format!("<{}", name)) {
            if let Some(args) = first_json_object(&text[pos..]) {
                return Some(synth_tool_msg(name, &args));
            }
        }
    }
    None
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
    /// `tool_calls`. Returns the raw assistant `message` object (which contains
    /// `content` and/or `tool_calls`).
    pub async fn groq_chat(messages: &Value, tools: Option<&Value>) -> Result<Value, String> {
        let api_key = config::groq_api_key();
        if api_key.is_empty() {
            return Err("GROQ_API_KEY not configured".into());
        }
        let client = http_client()?;
        let mut body = json!({
            "model": "llama-3.3-70b-versatile",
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

    /// Multimodal generation via a Google `generateContent` model. `images` are
    /// `(mime_type, base64_data)` pairs sent as `inline_data` parts.
    async fn gemini_generate(
        model: &str,
        prompt: &str,
        images: &[(String, String)],
    ) -> Result<String, String> {
        let api_key = config::gemini_api_key();
        if api_key.is_empty() {
            return Err("GEMINI_API_KEY not configured".into());
        }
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

    /// Answer a prompt about one or more images. Routes to Gemma
    /// (`gemma-4-31b-it`) first, falling back to multimodal Gemini.
    pub async fn vision(prompt: &str, images: &[(String, String)]) -> (bool, String) {
        let guided = format!(
            "Kamu Nixie, asisten Discord. Jawab natural, ringkas, dan ramah dalam \
             Bahasa Indonesia. Hindari format bullet berlebihan.\n\n{}",
            prompt
        );
        match Self::gemini_generate(GEMMA_VISION_MODEL, &guided, images).await {
            Ok(resp) => (true, Self::format_response(&resp)),
            Err(gemma_err) => {
                log_warn!("Gemma vision failed, falling back to Gemini: {}", gemma_err);
                match Self::gemini_generate(GEMINI_VISION_MODEL, &guided, images).await {
                    Ok(resp) => (true, Self::format_response(&resp)),
                    Err(gemini_err) => {
                        log_err!(
                            "Vision failed. Gemma: {} | Gemini: {}",
                            gemma_err,
                            gemini_err
                        );
                        (
                            false,
                            "❌ Maaf, aku gagal memproses gambar/file itu. Coba lagi nanti."
                                .to_string(),
                        )
                    }
                }
            }
        }
    }

    async fn groq_request(prompt: &str) -> Result<String, String> {
        let api_key = config::groq_api_key();
        if api_key.is_empty() {
            return Err("GROQ_API_KEY not configured".into());
        }
        let client = http_client()?;
        let body = json!({
            "model": "llama-3.3-70b-versatile",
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

    async fn gemini_request(prompt: &str) -> Result<String, String> {
        let api_key = config::gemini_api_key();
        if api_key.is_empty() {
            return Err("GEMINI_API_KEY not configured".into());
        }
        let client = http_client()?;
        let body = json!({
            "contents": [{"parts": [{"text": prompt.trim()}]}]
        });
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent?key={}",
            api_key
        );
        let resp = client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&body)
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
        v["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| "Gemini: No content in response".into())
    }

    pub async fn send_request(prompt: &str) -> (bool, String) {
        match Self::groq_request(prompt).await {
            Ok(response) => (true, Self::format_response(&response)),
            Err(groq_err) => {
                log_warn!("Groq failed, falling back to Gemini: {}", groq_err);
                match Self::gemini_request(prompt).await {
                    Ok(response) => (true, Self::format_response(&response)),
                    Err(gemini_err) => {
                        log_err!(
                            "Both AI services failed. Groq: {} | Gemini: {}",
                            groq_err,
                            gemini_err
                        );
                        (
                            false,
                            format!("❌ Maaf, layanan AI sedang bermasalah. Coba lagi nanti."),
                        )
                    }
                }
            }
        }
    }

    pub fn split_long_message(content: &str) -> Vec<String> {
        Self::split_response(content)
    }
}
