//! Runtime configuration, loaded once from a `.env` file (with process-env
//! overrides and sensible defaults). Values are read via the accessor functions
//! below; call `config::init()` once at startup before using them.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Fixed protocol header names (not configuration — the values live in `.env`).
pub const HEADER_USER_AUTHOR: &str = "x-user-author";
pub const HEADER_KAMPUS_USER: &str = "x-kampus-user";

/// Resolved configuration.
pub struct Config {
    pub database_url: String,
    /// Separate database for Discord AI state (conversation memory + personas).
    pub discord_database_url: String,
    pub bind_addr: String,
    pub api_base: String,
    pub expect_user_author: String,
    pub expect_kampus_user: String,
    pub default_user_id: i64,
    pub default_category_id: i64,
    pub per_page: i64,
    pub storage_dir: String,
    pub discord_token: String,
    pub app_discord_id: String,
    pub groq_api_key: String,
    /// Additional Groq keys, tried in turn when the earlier ones are
    /// rate-limited/exhausted.
    pub groq_api_key_2: String,
    pub groq_api_key_3: String,
    pub groq_api_key_4: String,
    pub gemini_api_key: String,
    /// Additional Gemini/Gemma keys (same Google API), tried in turn when the
    /// earlier ones are rate-limited/exhausted.
    pub gemini_api_key_2: String,
    pub gemini_api_key_3: String,
    pub spotify_client_id: String,
    pub spotify_client_secret: String,
    pub discord_public_key: String,
    /// Paths to the `ocrs` model files used by the image-OCR tool.
    pub ocr_detection_model: String,
    pub ocr_recognition_model: String,
    pub ig_id: String,
    pub secret_ig: String,
    pub ig_redirect_uri: String,
}

static CFG: OnceLock<Config> = OnceLock::new();

fn cfg() -> &'static Config {
    CFG.get()
        .expect("config not initialized; call config::init() first")
}

// ---- accessors --------------------------------------------------------------

pub fn database_url() -> &'static str {
    &cfg().database_url
}
pub fn discord_database_url() -> &'static str {
    &cfg().discord_database_url
}
pub fn bind_addr() -> &'static str {
    &cfg().bind_addr
}
pub fn api_base() -> &'static str {
    &cfg().api_base
}
pub fn expect_user_author() -> &'static str {
    &cfg().expect_user_author
}
pub fn expect_kampus_user() -> &'static str {
    &cfg().expect_kampus_user
}
pub fn default_user_id() -> i64 {
    cfg().default_user_id
}
pub fn default_category_id() -> i64 {
    cfg().default_category_id
}
pub fn per_page() -> i64 {
    cfg().per_page
}
pub fn storage_dir() -> &'static str {
    &cfg().storage_dir
}
pub fn discord_token() -> &'static str {
    &cfg().discord_token
}
pub fn app_discord_id() -> &'static str {
    &cfg().app_discord_id
}
pub fn groq_api_key() -> &'static str {
    &cfg().groq_api_key
}
pub fn groq_api_key_2() -> &'static str {
    &cfg().groq_api_key_2
}
pub fn groq_api_key_3() -> &'static str {
    &cfg().groq_api_key_3
}
pub fn groq_api_key_4() -> &'static str {
    &cfg().groq_api_key_4
}
pub fn gemini_api_key() -> &'static str {
    &cfg().gemini_api_key
}
pub fn gemini_api_key_2() -> &'static str {
    &cfg().gemini_api_key_2
}
pub fn gemini_api_key_3() -> &'static str {
    &cfg().gemini_api_key_3
}
pub fn spotify_client_id() -> &'static str {
    &cfg().spotify_client_id
}
pub fn spotify_client_secret() -> &'static str {
    &cfg().spotify_client_secret
}
pub fn discord_public_key() -> &'static str {
    &cfg().discord_public_key
}
pub fn ocr_detection_model() -> &'static str {
    &cfg().ocr_detection_model
}
pub fn ocr_recognition_model() -> &'static str {
    &cfg().ocr_recognition_model
}
pub fn ig_id() -> &'static str {
    &cfg().ig_id
}
pub fn secret_ig() -> &'static str {
    &cfg().secret_ig
}
pub fn ig_redirect_uri() -> &'static str {
    &cfg().ig_redirect_uri
}

// ---- loading ----------------------------------------------------------------

/// Parse a `.env` file into a key→value map. Blank lines and `#` comments are
/// skipped; surrounding quotes and an optional `export ` prefix are stripped.
fn parse_env_file(path: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(content) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_string();
            let mut val = v.trim();
            // Strip matching surrounding quotes.
            if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
            {
                val = &val[1..val.len() - 1];
            }
            map.insert(key, val.to_string());
        }
    }
    map
}

/// Look up a key: process env wins, then `.env`, else `None`.
fn lookup(env: &HashMap<String, String>, key: &str) -> Option<String> {
    std::env::var(key).ok().or_else(|| env.get(key).cloned())
}

fn get_str(env: &HashMap<String, String>, key: &str, default: &str) -> String {
    lookup(env, key).unwrap_or_else(|| default.to_string())
}

fn get_i64(env: &HashMap<String, String>, key: &str, default: i64) -> i64 {
    lookup(env, key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Percent-encode characters that would break a `mysql://` URL's userinfo.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Load configuration from `.env` (+ process env) into the global slot.
pub fn init() {
    let env = parse_env_file(".env");

    // Prefer an explicit DATABASE_URL; otherwise assemble from DB_* parts.
    let database_url = lookup(&env, "DATABASE_URL").unwrap_or_else(|| {
        let host = get_str(&env, "DB_HOST", "127.0.0.1");
        let port = get_str(&env, "DB_PORT", "3306");
        let db = get_str(&env, "DB_DATABASE", "db_hmpstrpl");
        let user = get_str(&env, "DB_USERNAME", "root");
        let pass = get_str(&env, "DB_PASSWORD", "");
        format!(
            "mysql://{}:{}@{}:{}/{}",
            url_encode(&user),
            url_encode(&pass),
            host,
            port,
            db
        )
    });

    // Discord AI state lives in its own database. Prefer an explicit
    // DISCORD_DATABASE_URL; otherwise reuse the main host/credentials with the
    // DB_DATABASE_DISCORD schema (default: db_hmps_discord).
    let discord_database_url = lookup(&env, "DISCORD_DATABASE_URL").unwrap_or_else(|| {
        let host = get_str(&env, "DB_HOST", "127.0.0.1");
        let port = get_str(&env, "DB_PORT", "3306");
        let db = get_str(&env, "DB_DATABASE_DISCORD", "db_hmps_discord");
        let user = get_str(&env, "DB_USERNAME", "root");
        let pass = get_str(&env, "DB_PASSWORD", "");
        format!(
            "mysql://{}:{}@{}:{}/{}",
            url_encode(&user),
            url_encode(&pass),
            host,
            port,
            db
        )
    });

    let config = Config {
        database_url,
        discord_database_url,
        bind_addr: get_str(&env, "BIND_ADDR", "127.0.0.1:5000"),
        api_base: get_str(&env, "API_BASE", "/api/v1"),
        expect_user_author: get_str(&env, "API_USER_AUTHOR", ""),
        expect_kampus_user: get_str(&env, "API_KAMPUS_USER", ""),
        default_user_id: get_i64(&env, "DEFAULT_USER_ID", 1),
        default_category_id: get_i64(&env, "DEFAULT_CATEGORY_ID", 1),
        per_page: get_i64(&env, "PER_PAGE", 10),
        storage_dir: get_str(&env, "STORAGE_DIR", "storage/app/public"),
        discord_token: get_str(&env, "DISCORD_TOKEN", ""),
        app_discord_id: get_str(&env, "APP_DISCORD_ID", ""),
        groq_api_key: get_str(&env, "GROQ_API_KEY", ""),
        groq_api_key_2: get_str(&env, "GROQ_API_KEY_2", ""),
        groq_api_key_3: get_str(&env, "GROQ_API_KEY_3", ""),
        groq_api_key_4: get_str(&env, "GROQ_API_KEY_4", ""),
        gemini_api_key: get_str(&env, "GEMINI_API_KEY", ""),
        gemini_api_key_2: get_str(&env, "GEMINI_API_KEY_2", ""),
        gemini_api_key_3: get_str(&env, "GEMINI_API_KEY_3", ""),
        spotify_client_id: get_str(&env, "SPOTIFY_CLIENT_ID", ""),
        spotify_client_secret: get_str(&env, "SPOTIFY_CLIENT_SECRET", ""),
        discord_public_key: get_str(&env, "DISCORD_PUBLIC_KEY", ""),
        ocr_detection_model: get_str(&env, "OCR_DETECTION_MODEL", "models/text-detection.rten"),
        ocr_recognition_model: get_str(
            &env,
            "OCR_RECOGNITION_MODEL",
            "models/text-recognition.rten",
        ),
        ig_id: get_str(&env, "IG_ID", ""),
        secret_ig: get_str(&env, "SECRET_IG", ""),
        ig_redirect_uri: get_str(&env, "IG_REDIRECT_URI", ""),
    };

    let _ = CFG.set(config);
}
