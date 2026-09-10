//! Instagram Graph API v26.0 service integration.
//!
//! Handles:
//! - OAuth URL generation with admin instructions.
//! - Short-lived code exchange to 60-day long-lived access token.
//! - Token persistence in MySQL (`instagram_tokens` table).
//! - Automatic and manual token refresh (resetting the 60-day expiration).
//! - Media feed and Reels fetching with in-memory caching (15-min TTL) to prevent rate-limit exhaustion.

use std::sync::RwLock;
use std::time::{Duration, Instant};

use mysql::Value as MyValue;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

use crate::config;
use crate::database::mysql as db;
use crate::handlers::common::p;

pub const GRAPH_VERSION: &str = "v26.0";
const CACHE_TTL_SECS: u64 = 15 * 60; // 15 minutes

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstagramTokenRecord {
    pub id: i64,
    pub access_token: String,
    pub token_type: String,
    pub user_id: Option<String>,
    pub username: Option<String>,
    pub expires_at: Option<String>,
    pub is_expired: bool,
    pub days_left: Option<i64>,
}

struct CacheEntry {
    data: Json,
    timestamp: Instant,
}

static FEED_CACHE: RwLock<Option<CacheEntry>> = RwLock::new(None);

/// Ensure the `instagram_tokens` table exists in the database.
pub fn init_db() -> Result<(), mysql::Error> {
    let sql = "CREATE TABLE IF NOT EXISTS instagram_tokens ( \
        id INT AUTO_INCREMENT PRIMARY KEY, \
        access_token TEXT NOT NULL, \
        token_type VARCHAR(50) DEFAULT 'bearer', \
        user_id VARCHAR(100) NULL, \
        username VARCHAR(100) NULL, \
        expires_at DATETIME NULL, \
        created_at DATETIME DEFAULT CURRENT_TIMESTAMP, \
        updated_at DATETIME DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP \
    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;";
    db::execute(sql, p(vec![]))?;
    Ok(())
}

/// Retrieve the active/latest Instagram token from the database.
pub fn get_saved_token() -> Result<Option<InstagramTokenRecord>, String> {
    let row = db::query_one(
        "SELECT id, access_token, token_type, user_id, username, \
         expires_at, \
         IF(expires_at IS NOT NULL AND expires_at < NOW(), 1, 0) as is_expired, \
         TIMESTAMPDIFF(DAY, NOW(), expires_at) as days_left \
         FROM instagram_tokens ORDER BY id DESC LIMIT 1",
        p(vec![]),
    )
    .map_err(|e| format!("Database error querying instagram_tokens: {}", e))?;

    let Some(row) = row else {
        return Ok(None);
    };

    let id = row.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let access_token = row
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let token_type = row
        .get("token_type")
        .and_then(|v| v.as_str())
        .unwrap_or("bearer")
        .to_string();
    let user_id = row
        .get("user_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let username = row
        .get("username")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let expires_at = row
        .get("expires_at")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let is_expired = row.get("is_expired").and_then(|v| v.as_i64()).unwrap_or(0) == 1;
    let days_left = row.get("days_left").and_then(|v| v.as_i64());

    Ok(Some(InstagramTokenRecord {
        id,
        access_token,
        token_type,
        user_id,
        username,
        expires_at,
        is_expired,
        days_left,
    }))
}

/// Save or update the Instagram token in the database.
pub fn save_token(
    access_token: &str,
    expires_in_secs: Option<i64>,
    user_id: Option<&str>,
    username: Option<&str>,
) -> Result<(), String> {
    let expires_expr = match expires_in_secs {
        Some(secs) => format!("DATE_ADD(NOW(), INTERVAL {} SECOND)", secs),
        None => "DATE_ADD(NOW(), INTERVAL 60 DAY)".to_string(),
    };

    let sql = format!(
        "INSERT INTO instagram_tokens (access_token, token_type, user_id, username, expires_at, created_at, updated_at) \
         VALUES (?, 'bearer', ?, ?, {}, NOW(), NOW())",
        expires_expr
    );

    db::execute(
        &sql,
        p(vec![
            MyValue::from(access_token),
            user_id
                .map(|u| MyValue::from(u))
                .unwrap_or(MyValue::NULL),
            username
                .map(|u| MyValue::from(u))
                .unwrap_or(MyValue::NULL),
        ]),
    )
    .map_err(|e| format!("Failed to save instagram token: {}", e))?;

    // Invalidate feed cache when token changes
    clear_feed_cache();
    Ok(())
}

/// Clear the in-memory feed cache.
pub fn clear_feed_cache() {
    if let Ok(mut lock) = FEED_CACHE.write() {
        *lock = None;
    }
}

/// Generate the Instagram OAuth Authorization URL with admin instructions.
pub fn generate_auth_url(custom_redirect: Option<&str>) -> Result<Json, String> {
    let client_id = config::ig_id();
    if client_id.is_empty() {
        return Err("IG_ID belum dikonfigurasi di file .env".to_string());
    }

    let redirect_uri = custom_redirect
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let conf = config::ig_redirect_uri();
            if !conf.is_empty() {
                Some(conf)
            } else {
                None
            }
        })
        .unwrap_or("https://localhost:3000/dashboard");

    // Instagram API with Instagram Login scopes:
    let scope = "instagram_business_basic,instagram_business_manage_messages,instagram_business_manage_comments,instagram_business_content_publish";
    let encoded_redirect = url_encode(redirect_uri);
    let encoded_scope = url_encode(scope);

    let auth_url = format!(
        "https://www.instagram.com/oauth/authorize?enable_fb_login=0&force_authentication=1&client_id={}&redirect_uri={}&response_type=code&scope={}",
        client_id, encoded_redirect, encoded_scope
    );

    let instructions = vec![
        "1. Salin atau klik tautan `auth_url` di bawah ini dan buka di tab browser baru.",
        "2. Masuk (Login) menggunakan akun Instagram resmi HMPS TRPL.",
        "3. Pada halaman konfirmasi izin Meta, pilih akun yang sesuai dan klik 'Izinkan' / 'Allow'.",
        "4. Setelah dialihkan (redirect), periksa address bar browser Anda. Salin nilai parameter `code=...` (abaikan `#_` di akhir jika ada).",
        "5. Kirim kode tersebut ke backend melalui endpoint `POST /api/v1/admin/instagram/exchange` dengan body `{ \"code\": \"KODE_DARI_STEP_4\" }`.",
        "6. Backend akan otomatis menukar kode menjadi Long-Lived Token (aktif 60 hari) dan menyimpannya di sistem."
    ];

    Ok(json!({
        "client_id": client_id,
        "redirect_uri": redirect_uri,
        "graph_version": GRAPH_VERSION,
        "auth_url": auth_url,
        "instructions": instructions
    }))
}

/// Exchange an authorization code (or raw token) for a 60-day Long-Lived Access Token.
pub async fn exchange_code_for_long_lived(
    code: &str,
    custom_redirect: Option<&str>,
) -> Result<InstagramTokenRecord, String> {
    let client_id = config::ig_id();
    let client_secret = config::secret_ig();

    if client_id.is_empty() || client_secret.is_empty() {
        return Err("IG_ID atau SECRET_IG belum dikonfigurasi di file .env".to_string());
    }

    let redirect_uri = custom_redirect
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let conf = config::ig_redirect_uri();
            if !conf.is_empty() {
                Some(conf)
            } else {
                None
            }
        })
        .unwrap_or("https://localhost:3000/dashboard");

    // Clean code if it ends with `#_` (common Instagram redirect artifact)
    let clean_code = code.trim().trim_end_matches("#_").trim();

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    // Step 1: Exchange code for Short-Lived Access Token
    let token_resp = client
        .post("https://api.instagram.com/oauth/access_token")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri),
            ("code", clean_code),
        ])
        .send()
        .await
        .map_err(|e| format!("Gagal memanggil https://api.instagram.com/oauth/access_token: {}", e))?;

    let token_status = token_resp.status();
    let token_text = token_resp
        .text()
        .await
        .map_err(|e| format!("Gagal membaca respons oauth: {}", e))?;

    if !token_status.is_success() {
        return Err(format!(
            "Instagram OAuth error ({}): {}",
            token_status, token_text
        ));
    }

    let token_json: Json = serde_json::from_str(&token_text)
        .map_err(|e| format!("Gagal mengurai JSON OAuth: {} (Body: {})", e, token_text))?;

    let short_token = token_json["access_token"]
        .as_str()
        .ok_or_else(|| format!("Tidak ditemukan access_token di respons: {}", token_text))?;
    let ig_user_id = token_json["user_id"]
        .as_str()
        .or_else(|| token_json["user_id"].as_i64().map(|_| ""))
        .unwrap_or("");
    let user_id_str = if ig_user_id.is_empty() {
        token_json["user_id"].to_string().replace('"', "")
    } else {
        ig_user_id.to_string()
    };

    // Step 2: Exchange Short-Lived Token for Long-Lived Token (60 days)
    let exchange_url = format!(
        "https://graph.instagram.com/access_token?grant_type=ig_exchange_token&client_secret={}&access_token={}",
        client_secret, short_token
    );

    let exchange_resp = client
        .get(&exchange_url)
        .send()
        .await
        .map_err(|e| format!("Gagal memanggil endpoint penukaran long-lived token: {}", e))?;

    let ex_status = exchange_resp.status();
    let ex_text = exchange_resp
        .text()
        .await
        .map_err(|e| format!("Gagal membaca respons long-lived token: {}", e))?;

    if !ex_status.is_success() {
        return Err(format!(
            "Instagram Long-Lived Token error ({}): {}",
            ex_status, ex_text
        ));
    }

    let ex_json: Json = serde_json::from_str(&ex_text).map_err(|e| {
        format!(
            "Gagal mengurai JSON Long-Lived Token: {} (Body: {})",
            e, ex_text
        )
    })?;

    let long_token = ex_json["access_token"]
        .as_str()
        .ok_or_else(|| format!("Tidak ditemukan long-lived access_token di: {}", ex_text))?;
    let expires_in = ex_json["expires_in"].as_i64().unwrap_or(60 * 86400);

    // Step 3: Fetch username from me endpoint (best effort)
    let username = fetch_account_username(&client, long_token).await.ok();

    // Step 4: Save to database
    save_token(
        long_token,
        Some(expires_in),
        Some(&user_id_str),
        username.as_deref(),
    )?;

    get_saved_token()?
        .ok_or_else(|| "Gagal mengambil data token yang baru disimpan".to_string())
}

/// Fetch username of the authenticated Instagram user using the access token.
async fn fetch_account_username(client: &reqwest::Client, token: &str) -> Result<String, String> {
    let url = format!(
        "https://graph.instagram.com/{}/me?fields=id,username&access_token={}",
        GRAPH_VERSION, token
    );
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Request username gagal: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("Gagal mengambil profil status: {}", resp.status()));
    }
    let body: Json = resp
        .json()
        .await
        .map_err(|e| format!("Parse json username gagal: {}", e))?;
    body["username"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| "Field username tidak ditemukan".to_string())
}

/// Refresh the long-lived access token, resetting its lifetime to 60 days.
pub async fn refresh_active_token() -> Result<InstagramTokenRecord, String> {
    let current = get_saved_token()?
        .ok_or_else(|| "Belum ada token Instagram yang tersimpan di database".to_string())?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    let url = format!(
        "https://graph.instagram.com/refresh_access_token?grant_type=ig_refresh_token&access_token={}",
        current.access_token
    );

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Gagal memanggil refresh token: {}", e))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Gagal membaca respons refresh: {}", e))?;

    if !status.is_success() {
        return Err(format!("Gagal refresh token Instagram ({}): {}", status, text));
    }

    let json: Json = serde_json::from_str(&text)
        .map_err(|e| format!("Parse JSON refresh token gagal: {}", e))?;

    let new_token = json["access_token"]
        .as_str()
        .unwrap_or(&current.access_token);
    let expires_in = json["expires_in"].as_i64().unwrap_or(60 * 86400);

    save_token(
        new_token,
        Some(expires_in),
        current.user_id.as_deref(),
        current.username.as_deref(),
    )?;

    get_saved_token()?
        .ok_or_else(|| "Gagal mengambil token setelah di-refresh".to_string())
}

/// Check if token is close to expiry (< 15 days left) and refresh it in background.
async fn auto_refresh_if_needed(record: &InstagramTokenRecord) {
    if let Some(days) = record.days_left {
        if days < 15 && days > 0 {
            crate::log_info!(
                "[Instagram] Token tersisa {} hari, memicu auto-refresh 60 hari...",
                days
            );
            if let Err(e) = refresh_active_token().await {
                crate::log_err!("[Instagram] Auto-refresh gagal: {}", e);
            } else {
                crate::log_info!("[Instagram] Auto-refresh berhasil! Token diperpanjang 60 hari.");
            }
        }
    }
}

/// Fetch Instagram media feed from Graph API v26.0, using in-memory cache.
pub async fn get_feed(
    limit: usize,
    filter_type: Option<&str>,
) -> Result<Json, String> {
    // 1. Check in-memory cache
    if let Ok(lock) = FEED_CACHE.read() {
        if let Some(entry) = lock.as_ref() {
            if entry.timestamp.elapsed() < Duration::from_secs(CACHE_TTL_SECS) {
                return Ok(filter_media_response(&entry.data, limit, filter_type));
            }
        }
    }

    // 2. Token from DB
    let token_rec = get_saved_token()?
        .ok_or_else(|| "Akun Instagram belum ditautkan oleh Admin. Silakan hubungkan di Dashboard Admin.".to_string())?;

    if token_rec.is_expired {
        return Err("Token Instagram telah kedaluwarsa. Silakan login ulang di Dashboard Admin.".to_string());
    }

    // Check auto refresh in background
    let token_clone = token_rec.clone();
    tokio::spawn(async move {
        auto_refresh_if_needed(&token_clone).await;
    });

    // 3. Fetch from Instagram Graph API v26.0
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    let fields = "id,caption,media_type,media_url,permalink,thumbnail_url,timestamp,children{id,media_type,media_url,thumbnail_url}";
    let url = format!(
        "https://graph.instagram.com/{}/me/media?fields={}&limit={}&access_token={}",
        GRAPH_VERSION,
        fields,
        limit.max(20), // fetch enough to allow type filtering
        token_rec.access_token
    );

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Gagal memanggil Instagram Graph API: {}", e))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Gagal membaca respons Graph API: {}", e))?;

    if !status.is_success() {
        return Err(format!("Instagram Graph API error ({}): {}", status, text));
    }

    let parsed: Json = serde_json::from_str(&text)
        .map_err(|e| format!("Parse JSON feed Instagram gagal: {}", e))?;

    // 4. Update in-memory cache
    if let Ok(mut lock) = FEED_CACHE.write() {
        *lock = Some(CacheEntry {
            data: parsed.clone(),
            timestamp: Instant::now(),
        });
    }

    Ok(filter_media_response(&parsed, limit, filter_type))
}

/// Fetch detail of a single Instagram media post by ID.
pub async fn get_media_detail(media_id: &str) -> Result<Json, String> {
    let token_rec = get_saved_token()?
        .ok_or_else(|| "Akun Instagram belum ditautkan oleh Admin.".to_string())?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    let fields = "id,caption,media_type,media_url,permalink,thumbnail_url,timestamp,children{id,media_type,media_url,thumbnail_url}";
    let url = format!(
        "https://graph.instagram.com/{}/{}?fields={}&access_token={}",
        GRAPH_VERSION, media_id, fields, token_rec.access_token
    );

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Gagal memanggil detail media Instagram: {}", e))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Gagal membaca respons detail media: {}", e))?;

    if !status.is_success() {
        return Err(format!("Instagram Graph API error ({}): {}", status, text));
    }

    let parsed: Json = serde_json::from_str(&text)
        .map_err(|e| format!("Parse JSON detail media gagal: {}", e))?;

    Ok(parsed)
}

/// Filter media items based on requested count and type ('reels'/'video', 'image', 'all').
fn filter_media_response(data: &Json, limit: usize, filter_type: Option<&str>) -> Json {
    let items = match data.get("data").and_then(|v| v.as_array()) {
        Some(arr) => arr,
        None => return json!({ "items": [], "total": 0 }),
    };

    let target_type = filter_type.unwrap_or("all").to_lowercase();

    let filtered: Vec<Json> = items
        .iter()
        .filter(|item| {
            let m_type = item
                .get("media_type")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_uppercase();
            let permalink = item
                .get("permalink")
                .and_then(|p| p.as_str())
                .unwrap_or("");

            match target_type.as_str() {
                "reels" | "reel" | "video" => {
                    m_type == "VIDEO" || permalink.contains("/reel/")
                }
                "image" | "photos" => {
                    m_type == "IMAGE" || m_type == "CAROUSEL_ALBUM"
                }
                _ => true, // "all"
            }
        })
        .take(limit)
        .cloned()
        .collect();

    json!({
        "items": filtered,
        "total": filtered.len(),
        "graph_version": GRAPH_VERSION,
        "cached": true
    })
}

fn url_encode(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Helper to block on an async future from a synchronous worker thread.
pub fn execute_async<F>(fut: F) -> F::Output
where
    F: std::future::Future,
{
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(fut),
        Err(e) => panic!("Failed to create local tokio runtime: {}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_encode() {
        assert_eq!(url_encode("hello world!"), "hello%20world%21");
        assert_eq!(url_encode("abc-123_.~"), "abc-123_.~");
    }

    #[test]
    fn test_filter_media_response() {
        let sample = json!({
            "data": [
                {
                    "id": "1",
                    "media_type": "IMAGE",
                    "permalink": "https://instagram.com/p/123/"
                },
                {
                    "id": "2",
                    "media_type": "VIDEO",
                    "permalink": "https://instagram.com/reel/456/"
                },
                {
                    "id": "3",
                    "media_type": "CAROUSEL_ALBUM",
                    "permalink": "https://instagram.com/p/789/"
                }
            ]
        });

        // Test filter all
        let all = filter_media_response(&sample, 10, Some("all"));
        assert_eq!(all["total"].as_u64().unwrap(), 3);

        // Test filter reels
        let reels = filter_media_response(&sample, 10, Some("reels"));
        assert_eq!(reels["total"].as_u64().unwrap(), 1);
        assert_eq!(reels["items"][0]["id"].as_str().unwrap(), "2");

        // Test filter images
        let images = filter_media_response(&sample, 10, Some("image"));
        assert_eq!(images["total"].as_u64().unwrap(), 2);
    }
}


