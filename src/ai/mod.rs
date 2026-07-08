pub mod chat;
pub mod memory;
pub mod tools;

use crate::{config, log_err, log_warn};
use serde_json::{Value, json};
use std::time::Duration;

/// Shared HTTP timeout for AI provider requests. Kept well under Discord's
/// 15-minute deferred-response window but long enough for slow generations.
const AI_TIMEOUT: Duration = Duration::from_secs(30);

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(AI_TIMEOUT)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))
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
