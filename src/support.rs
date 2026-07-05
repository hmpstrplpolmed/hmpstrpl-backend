//! Shared helpers used across handlers: slugs, uuids, randomness, file uploads,
//! password hashing, Sanctum-style tokens, and pagination envelopes.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};

use crate::config;
use crate::server::http::UploadedFile;

/// Laravel `Str::slug` equivalent: lowercase, non-alphanumerics to `-`,
/// collapsed and trimmed.
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// Random UUID v4 string.
pub fn gen_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Current unix time in seconds.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// `n` random bytes from the OS, falling back to a time-seeded value.
fn rand_bytes(n: usize) -> Vec<u8> {
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let mut buf = vec![0u8; n];
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    (0..n).map(|i| ((seed >> (i % 16)) as u8) ^ (i as u8)).collect()
}

/// Lowercase hex string of `n_bytes` random bytes (so length == 2 * n_bytes).
pub fn rand_hex(n_bytes: usize) -> String {
    rand_bytes(n_bytes)
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// A Laravel-style random filename token, `time()_rand10.ext`.
pub fn upload_filename(ext: &str) -> String {
    let rand: String = rand_hex(5); // 10 hex chars
    format!("{}_{}.{}", now_unix(), rand, ext)
}

fn extension_of(filename: &str) -> String {
    Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_ascii_lowercase()
}

/// Persist an uploaded file under `STORAGE_DIR/subdir`, returning the stored
/// filename (not the full path), matching the PHP behaviour of storing just the
/// basename in the DB.
pub fn store_upload(file: &UploadedFile, subdir: &str) -> std::io::Result<String> {
    let ext = extension_of(&file.filename);
    let name = upload_filename(&ext);
    let dir = format!("{}/{}", config::storage_dir(), subdir.trim_matches('/'));
    fs::create_dir_all(&dir)?;
    let full = format!("{}/{}", dir, name);
    fs::write(&full, &file.data)?;
    Ok(name)
}

/// Delete a previously stored upload; ignores missing files.
pub fn delete_upload(subdir: &str, filename: &str) {
    if filename.is_empty() {
        return;
    }
    let full = format!("{}/{}/{}", config::storage_dir(), subdir.trim_matches('/'), filename);
    let _ = fs::remove_file(full);
}

// ---------------------------------------------------------------------------
// Passwords (bcrypt, compatible with Laravel's `Hash::make` / `Hash::check`)
// ---------------------------------------------------------------------------

pub fn hash_password(plain: &str) -> String {
    bcrypt::hash(plain, bcrypt::DEFAULT_COST).unwrap_or_default()
}

pub fn verify_password(plain: &str, hash: &str) -> bool {
    bcrypt::verify(plain, hash).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Sanctum-style personal access tokens
// ---------------------------------------------------------------------------

/// SHA-256 hex of a token's plaintext portion (what Sanctum stores in the DB).
pub fn token_hash(plain: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(plain.as_bytes());
    hasher.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

/// Split an incoming `Authorization: Bearer {id}|{plain}` token into its parts.
pub fn parse_bearer(header: &str) -> Option<(i64, String)> {
    let token = header.strip_prefix("Bearer ").or_else(|| header.strip_prefix("bearer "))?;
    let (id, plain) = token.split_once('|')?;
    Some((id.parse().ok()?, plain.to_string()))
}

// ---------------------------------------------------------------------------
// Pagination
// ---------------------------------------------------------------------------

/// Build a Laravel-length-aware paginator envelope around `data`.
pub fn paginator(data: Vec<Json>, total: i64, page: i64, per_page: i64, path: &str) -> Json {
    let last_page = if per_page > 0 {
        ((total as f64) / (per_page as f64)).ceil() as i64
    } else {
        1
    }
    .max(1);
    let count = data.len() as i64;
    let from = if count == 0 { Json::Null } else { json!((page - 1) * per_page + 1) };
    let to = if count == 0 { Json::Null } else { json!((page - 1) * per_page + count) };
    let next = if page < last_page {
        json!(format!("{}?page={}", path, page + 1))
    } else {
        Json::Null
    };
    let prev = if page > 1 {
        json!(format!("{}?page={}", path, page - 1))
    } else {
        Json::Null
    };

    json!({
        "current_page": page,
        "data": data,
        "first_page_url": format!("{}?page=1", path),
        "from": from,
        "last_page": last_page,
        "last_page_url": format!("{}?page={}", path, last_page),
        "next_page_url": next,
        "path": path,
        "per_page": per_page,
        "prev_page_url": prev,
        "to": to,
        "total": total,
    })
}

/// Parse `?page=` query into a 1-based page number (min 1).
pub fn page_param(page: Option<&str>) -> i64 {
    page.and_then(|p| p.parse::<i64>().ok()).unwrap_or(1).max(1)
}
