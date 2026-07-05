//! Static file serving for uploaded assets.
//!
//! Mirrors Laravel's public-disk convention: a request to `/storage/<path>` is
//! served from `storage/app/public/<path>` (where `store_upload` writes files).

use std::path::{Component, Path, PathBuf};

use crate::config;
use crate::server::http::Response;

/// Guess a Content-Type from a file extension.
fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("pdf") => "application/pdf",
        Some("doc") => "application/msword",
        Some("docx") => {
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        }
        Some("xls") => "application/vnd.ms-excel",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Reject any path containing `..`, absolute roots, or prefixes so a request can
/// never escape the storage directory.
fn is_safe(rel: &str) -> bool {
    !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Serve `GET /storage/{rel}` from `storage/app/public/{rel}`.
pub fn serve(rel: &str) -> Response {
    if !is_safe(rel) {
        return Response::new(403, "text/plain", b"Forbidden".to_vec());
    }
    let mut full = PathBuf::from(config::storage_dir());
    full.push(rel);

    match std::fs::read(&full) {
        Ok(bytes) => {
            crate::debug!("serving static file {} ({} bytes)", full.display(), bytes.len());
            Response::new(200, content_type(&full), bytes)
        }
        Err(_) => {
            crate::debug!("static file not found: {}", full.display());
            Response::new(404, "text/plain", b"File not found".to_vec())
        }
    }
}
