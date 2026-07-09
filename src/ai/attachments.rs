//! Persistence for Discord uploads (images + PDFs). The raw bytes are written to
//! disk under the app storage dir (`storage/app/public/discord/`); the DB table
//! `ai_attachments` tracks metadata + the stored path so a later mention in the
//! same channel can reuse the file as context for the vision model.
//!
//! All functions are **blocking** (fs + the sync mysql driver). Call them from
//! an async task via `tokio::task::spawn_blocking`.

use crate::database::discord as db;
use crate::{config, log_err, log_info};
use mysql::params;
use std::path::{Path, PathBuf};

/// Only reuse attachments uploaded within this window (minutes) as context, so
/// an old file doesn't get attached to an unrelated later conversation.
pub const CONTEXT_WINDOW_MINS: u64 = 30;

/// A stored attachment's metadata (bytes are read separately from `stored_path`).
#[derive(Debug, Clone)]
pub struct StoredAttachment {
    pub filename: String,
    pub mime_type: String,
    pub stored_path: String,
}

/// Directory under the app storage where Discord uploads are kept.
fn storage_dir() -> PathBuf {
    Path::new(config::storage_dir()).join("discord")
}

/// Persist one uploaded file to disk and record it in the DB. Returns the stored
/// path on success (the DB insert failing is logged but not fatal — the file is
/// still on disk).
pub fn save(
    guild_id: &str,
    user_id: &str,
    channel_id: &str,
    message_id: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> Option<String> {
    let dir = storage_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log_err!("attachments: mkdir {} failed: {}", dir.display(), e);
        return None;
    }
    // Store under a unique name to avoid collisions, preserving the extension.
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin");
    let path = dir.join(format!("{}.{}", uuid::Uuid::new_v4(), ext));
    if let Err(e) = std::fs::write(&path, bytes) {
        log_err!("attachments: write {} failed: {}", path.display(), e);
        return None;
    }
    let stored_path = path.to_string_lossy().to_string();

    let sql = "INSERT INTO ai_attachments \
               (guild_id, user_id, channel_id, message_id, filename, mime_type, stored_path, size_bytes) \
               VALUES (:g, :u, :c, :m, :f, :mt, :p, :s)";
    if let Err(e) = db::execute(
        sql,
        params! {
            "g" => guild_id, "u" => user_id, "c" => channel_id, "m" => message_id,
            "f" => filename, "mt" => mime, "p" => &stored_path, "s" => bytes.len() as u64,
        },
    ) {
        log_err!("attachments: db insert failed: {}", e);
    }
    log_info!("attachments: stored {} ({} bytes)", filename, bytes.len());
    Some(stored_path)
}

/// The most recent attachments a user uploaded in a channel, within
/// `CONTEXT_WINDOW_MINS`, newest first (capped at `limit`).
pub fn recent(
    guild_id: &str,
    user_id: &str,
    channel_id: &str,
    limit: u64,
) -> Vec<StoredAttachment> {
    let sql = "SELECT filename, mime_type, stored_path FROM ai_attachments \
               WHERE guild_id = :g AND user_id = :u AND channel_id = :c \
                 AND created_at >= DATE_SUB(NOW(), INTERVAL :mins MINUTE) \
               ORDER BY id DESC LIMIT :lim";
    match db::query_all(
        sql,
        params! {
            "g" => guild_id, "u" => user_id, "c" => channel_id,
            "mins" => CONTEXT_WINDOW_MINS, "lim" => limit,
        },
    ) {
        Ok(rows) => rows
            .iter()
            .filter_map(|r| {
                Some(StoredAttachment {
                    filename: r.get("filename")?.as_str()?.to_string(),
                    mime_type: r.get("mime_type")?.as_str()?.to_string(),
                    stored_path: r.get("stored_path")?.as_str()?.to_string(),
                })
            })
            .collect(),
        Err(e) => {
            log_err!("attachments: recent query failed: {}", e);
            Vec::new()
        }
    }
}

/// Read a stored attachment's bytes back from disk.
pub fn read_bytes(path: &str) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(b) => Some(b),
        Err(e) => {
            log_err!("attachments: read {} failed: {}", path, e);
            None
        }
    }
}
