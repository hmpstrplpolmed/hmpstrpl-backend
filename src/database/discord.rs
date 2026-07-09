//! Separate connection pool for Discord AI state (conversation memory +
//! per-member personas). Lives in its own database (`DB_DATABASE_DISCORD`) so
//! it never mixes with the main HMPS schema.
//!
//! On startup we bootstrap the schema: create the database if missing, then
//! create the two tables. All access goes through the small JSON-returning
//! helpers below, mirroring `database::mysql`.

use mysql::prelude::*;
use mysql::{Params, Pool, Row};
use serde_json::Value as Json;
use std::sync::OnceLock;

use crate::config;
use crate::database::mysql::row_to_json;

static POOL: OnceLock<Pool> = OnceLock::new();

/// Split `mysql://user:pass@host:port/dbname` into `(server_url, dbname)`.
/// The server URL keeps everything up to (but not including) the database name
/// so we can connect without a database to run `CREATE DATABASE`.
fn split_db_name(url: &str) -> (String, String) {
    match url.rsplit_once('/') {
        Some((server, db)) if !db.is_empty() => (server.to_string(), db.to_string()),
        _ => (url.to_string(), String::new()),
    }
}

/// Bootstrap the AI database: ensure it exists, open the pool, create tables.
pub fn connect() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let url = config::discord_database_url();
    let (server_url, db_name) = split_db_name(url);

    // Create the database if it doesn't exist yet (connect without a schema).
    if !db_name.is_empty() {
        let server_pool = Pool::new(server_url.as_str())?;
        let mut conn = server_pool.get_conn()?;
        conn.query_drop(format!(
            "CREATE DATABASE IF NOT EXISTS `{}` \
             CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci",
            db_name
        ))?;
    }

    let pool = Pool::new(url)?;
    let mut conn = pool.get_conn()?;
    // Fail fast if unreachable.
    let _: Option<u8> = conn.query_first("SELECT 1")?;

    // Rolling conversation history: one row per message turn.
    conn.query_drop(
        "CREATE TABLE IF NOT EXISTS ai_conversations (
            id BIGINT AUTO_INCREMENT PRIMARY KEY,
            guild_id VARCHAR(32) NOT NULL,
            user_id VARCHAR(32) NOT NULL,
            role VARCHAR(16) NOT NULL,
            content MEDIUMTEXT NOT NULL,
            created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            INDEX idx_conv (guild_id, user_id, id)
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
    )?;

    // Evolving persona/profile notes the model maintains about each member.
    conn.query_drop(
        "CREATE TABLE IF NOT EXISTS ai_personas (
            guild_id VARCHAR(32) NOT NULL,
            user_id VARCHAR(32) NOT NULL,
            username VARCHAR(255) DEFAULT NULL,
            profile_notes MEDIUMTEXT DEFAULT NULL,
            updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
            PRIMARY KEY (guild_id, user_id)
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
    )?;

    // Uploaded attachments (images/PDFs). The bytes live on disk under the app
    // storage dir; this table only tracks metadata + the stored path so a later
    // mention in the same channel can reuse the file as context.
    conn.query_drop(
        "CREATE TABLE IF NOT EXISTS ai_attachments (
            id BIGINT AUTO_INCREMENT PRIMARY KEY,
            guild_id VARCHAR(32) NOT NULL,
            user_id VARCHAR(32) NOT NULL,
            channel_id VARCHAR(32) NOT NULL,
            message_id VARCHAR(32) DEFAULT NULL,
            filename VARCHAR(255) NOT NULL,
            mime_type VARCHAR(128) NOT NULL,
            stored_path VARCHAR(512) NOT NULL,
            size_bytes BIGINT NOT NULL DEFAULT 0,
            created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            INDEX idx_att (guild_id, user_id, channel_id, id)
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
    )?;

    POOL.set(pool)
        .map_err(|_| "discord database pool already initialized")?;
    Ok(())
}

fn pool() -> &'static Pool {
    POOL.get().expect("discord database pool not initialized")
}

pub fn query_all(sql: &str, params: Params) -> Result<Vec<Json>, mysql::Error> {
    let mut conn = pool().get_conn()?;
    let rows: Vec<Row> = conn.exec(sql, params)?;
    Ok(rows.iter().map(row_to_json).collect())
}

pub fn query_one(sql: &str, params: Params) -> Result<Option<Json>, mysql::Error> {
    let mut conn = pool().get_conn()?;
    let row: Option<Row> = conn.exec_first(sql, params)?;
    Ok(row.as_ref().map(row_to_json))
}

pub fn execute(sql: &str, params: Params) -> Result<(u64, u64), mysql::Error> {
    let mut conn = pool().get_conn()?;
    conn.exec_drop(sql, params)?;
    Ok((conn.affected_rows(), conn.last_insert_id()))
}
