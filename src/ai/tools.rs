//! Tool registry for the AI. Each tool maps to a real function in the project
//! (Spotify search, web search, …). `specs()` is sent to the model as the
//! OpenAI-style `tools` array; `dispatch()` runs the tool the model picked.

use crate::ai::attachments::StoredAttachment;
use crate::log_info;
use crate::rag::searcher;
use crate::spotify::SpotifyService;
use serde_json::{Value, json};

/// Names of the tools we expose — used to recognise malformed inline tool calls
/// the model sometimes writes as plain text.
pub const TOOL_NAMES: &[&str] = &["search_music", "web_search", "read_pdf", "read_image"];

/// Per-turn context handed to tools that act on the user's uploaded files. Holds
/// the attachments this member has recently sent in the channel, so `read_pdf` /
/// `read_image` know which file to open without the model passing a path.
#[derive(Default, Clone)]
pub struct ToolContext {
    pub attachments: Vec<StoredAttachment>,
}

impl ToolContext {
    /// Newest attachment whose mime/filename matches `pred`.
    fn find(&self, pred: impl Fn(&StoredAttachment) -> bool) -> Option<&StoredAttachment> {
        self.attachments.iter().find(|a| pred(a))
    }
}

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
        },
        {
            "type": "function",
            "function": {
                "name": "read_pdf",
                "description": "Baca & ekstrak teks dari file PDF yang baru saja dikirim user. \
                                Pakai ini kalau user bertanya tentang isi PDF-nya (mis. soal, dokumen, materi).",
                "parameters": { "type": "object", "properties": {}, "required": [] }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_image",
                "description": "Baca teks di dalam gambar yang baru dikirim user lewat OCR. \
                                Pakai kalau user bertanya soal tulisan/teks pada gambar.",
                "parameters": { "type": "object", "properties": {}, "required": [] }
            }
        }
    ])
}

/// Execute a tool the model requested. `args` is the parsed function arguments;
/// `ctx` carries the user's recent uploads for the file tools. Returns a string
/// (JSON or plain text) fed back to the model as the tool result. Never panics —
/// errors are returned as JSON so the model can react.
pub async fn dispatch(name: &str, args: &Value, ctx: &ToolContext) -> String {
    // Defense in depth: recovered/malformed calls can carry separator junk on
    // the name (`web_search=`, `functions.web_search`); strip everything that
    // isn't part of an identifier so the match below still recognises the tool.
    let name = name
        .trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .rsplit('.')
        .next()
        .unwrap_or(name);
    match name {
        "read_pdf" => read_attachment(ctx, is_pdf, "PDF").await,
        "read_image" => read_attachment(ctx, is_image, "gambar").await,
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
        other => {
            crate::log_warn!("[AI tool] unknown tool dispatched: '{}'", other);
            json!({"error": format!("unknown tool: {}", other)}).to_string()
        }
    }
}

fn is_pdf(a: &StoredAttachment) -> bool {
    a.mime_type.starts_with("application/pdf") || a.filename.to_lowercase().ends_with(".pdf")
}

fn is_image(a: &StoredAttachment) -> bool {
    a.mime_type.starts_with("image/")
}

/// Shared body for `read_pdf` / `read_image`: find the newest matching upload,
/// read + extract its text off the async worker, and return a JSON result the
/// model can use. `kind` is a human label for error messages.
async fn read_attachment(
    ctx: &ToolContext,
    matches: fn(&StoredAttachment) -> bool,
    kind: &str,
) -> String {
    let Some(att) = ctx.find(matches) else {
        return json!({ "error": format!("Tidak ada {} yang baru dikirim user.", kind) })
            .to_string();
    };
    let (path, filename, is_pdf_file) = (
        att.stored_path.clone(),
        att.filename.clone(),
        is_pdf(att),
    );
    log_info!("[AI tool] read_{} {}", if is_pdf_file { "pdf" } else { "image" }, filename);

    // Extraction is blocking + CPU-heavy (PDF parse / OCR inference).
    let result = tokio::task::spawn_blocking(move || {
        if is_pdf_file {
            crate::ai::extract::pdf_text(&path)
        } else {
            match crate::ai::attachments::read_bytes(&path) {
                Some(bytes) => crate::ai::extract::image_text(&bytes),
                None => Err("gagal membaca file dari penyimpanan".into()),
            }
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("task gagal: {}", e)));

    match result {
        Ok(text) => json!({ "filename": filename, "content": text }).to_string(),
        Err(e) => json!({ "filename": filename, "error": e }).to_string(),
    }
}
