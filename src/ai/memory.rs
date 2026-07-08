//! Per-member AI memory: rolling conversation history + an evolving persona
//! note the model maintains about each user. Backed by `database::discord`.
//!
//! All functions here are **blocking** (the `mysql` driver is sync). Callers on
//! an async task should wrap them in `tokio::task::spawn_blocking`.

use crate::database::discord as db;
use crate::log_err;
use mysql::params;

/// How many recent turns (user+assistant messages) to replay as context.
pub const HISTORY_LIMIT: usize = 20;

/// A stored chat turn.
#[derive(Debug, Clone)]
pub struct Turn {
    pub role: String,
    pub content: String,
}

/// Load the last `HISTORY_LIMIT` turns for a member, oldest-first.
pub fn load_history(guild_id: &str, user_id: &str) -> Vec<Turn> {
    let sql = "SELECT role, content FROM ai_conversations \
               WHERE guild_id = :g AND user_id = :u \
               ORDER BY id DESC LIMIT :lim";
    match db::query_all(
        sql,
        params! { "g" => guild_id, "u" => user_id, "lim" => HISTORY_LIMIT as u64 },
    ) {
        Ok(rows) => {
            let mut turns: Vec<Turn> = rows
                .iter()
                .filter_map(|r| {
                    Some(Turn {
                        role: r.get("role")?.as_str()?.to_string(),
                        content: r.get("content")?.as_str()?.to_string(),
                    })
                })
                .collect();
            turns.reverse(); // back to chronological order
            turns
        }
        Err(e) => {
            log_err!("Failed to load AI history: {}", e);
            Vec::new()
        }
    }
}

/// Append one turn and trim the member's history to `HISTORY_LIMIT * 2` rows so
/// the table can't grow without bound.
pub fn append_turn(guild_id: &str, user_id: &str, role: &str, content: &str) {
    let ins = "INSERT INTO ai_conversations (guild_id, user_id, role, content) \
               VALUES (:g, :u, :r, :c)";
    if let Err(e) = db::execute(
        ins,
        params! { "g" => guild_id, "u" => user_id, "r" => role, "c" => content },
    ) {
        log_err!("Failed to append AI turn: {}", e);
        return;
    }

    // Keep only the most recent rows for this member.
    let keep = (HISTORY_LIMIT * 2) as u64;
    let trim = "DELETE FROM ai_conversations \
                WHERE guild_id = :g AND user_id = :u AND id NOT IN (\
                    SELECT id FROM (\
                        SELECT id FROM ai_conversations \
                        WHERE guild_id = :g AND user_id = :u \
                        ORDER BY id DESC LIMIT :keep\
                    ) AS recent\
                )";
    if let Err(e) = db::execute(
        trim,
        params! { "g" => guild_id, "u" => user_id, "keep" => keep },
    ) {
        log_err!("Failed to trim AI history: {}", e);
    }
}

/// Load the persona notes the model has accumulated about a member, if any.
pub fn load_persona(guild_id: &str, user_id: &str) -> Option<String> {
    let sql = "SELECT profile_notes FROM ai_personas \
               WHERE guild_id = :g AND user_id = :u";
    match db::query_one(sql, params! { "g" => guild_id, "u" => user_id }) {
        Ok(Some(row)) => row
            .get("profile_notes")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty()),
        Ok(None) => None,
        Err(e) => {
            log_err!("Failed to load persona: {}", e);
            None
        }
    }
}

/// Upsert a member's persona notes (and remember their current username).
pub fn save_persona(guild_id: &str, user_id: &str, username: &str, notes: &str) {
    let sql = "INSERT INTO ai_personas (guild_id, user_id, username, profile_notes) \
               VALUES (:g, :u, :name, :notes) \
               ON DUPLICATE KEY UPDATE username = :name, profile_notes = :notes";
    if let Err(e) = db::execute(
        sql,
        params! { "g" => guild_id, "u" => user_id, "name" => username, "notes" => notes },
    ) {
        log_err!("Failed to save persona: {}", e);
    }
}
