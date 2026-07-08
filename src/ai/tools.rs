//! Tool registry for the AI. Each tool maps to a real function in the project
//! (Spotify search, web search, …). `specs()` is sent to the model as the
//! OpenAI-style `tools` array; `dispatch()` runs the tool the model picked.

use crate::log_info;
use crate::rag::searcher;
use crate::spotify::SpotifyService;
use serde_json::{Value, json};

/// Names of the tools we expose — used to recognise malformed inline tool calls
/// the model sometimes writes as plain text.
pub const TOOL_NAMES: &[&str] = &["search_music", "web_search"];

/// OpenAI/Groq `tools` array advertised to the model.
pub fn specs() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "search_music",
                "description": "Cari lagu/musik di Spotify berdasarkan judul lagu atau nama artis. \
                                Pakai ini kalau user minta dicarikan lagu/musik.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Judul lagu atau nama artis yang dicari"
                        }
                    },
                    "required": ["query"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "web_search",
                "description": "Cari informasi terkini di internet lewat search engine. \
                                Pakai untuk fakta terbaru, berita, harga, atau hal yang kamu tidak yakin/tidak tahu.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Kata kunci pencarian"
                        }
                    },
                    "required": ["query"]
                }
            }
        }
    ])
}

/// Execute a tool the model requested. `args` is the parsed function arguments.
/// Returns a string (JSON or plain text) fed back to the model as the tool
/// result. Never panics — errors are returned as JSON so the model can react.
pub async fn dispatch(name: &str, args: &Value) -> String {
    match name {
        "search_music" => {
            let query = args["query"].as_str().unwrap_or("").trim();
            if query.is_empty() {
                return json!({"error": "query kosong"}).to_string();
            }
            let mut spotify = SpotifyService::new();
            match spotify.search_track(query).await {
                Ok(data) => data.to_string(),
                Err(e) => {
                    log_info!("[AI tool] search_music error: {}", e);
                    json!({"error": e}).to_string()
                }
            }
        }
        "web_search" => {
            let query = args["query"].as_str().unwrap_or("").trim();
            if query.is_empty() {
                return json!({"error": "query kosong"}).to_string();
            }
            searcher::search(query).await
        }
        other => json!({"error": format!("unknown tool: {}", other)}).to_string(),
    }
}
