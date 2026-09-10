//! Instagram endpoints:
//! - Admin OAuth auth-url generator, token exchange, status check, and manual refresh.
//! - Public media feed and reels endpoints with in-memory caching.

use serde_json::json;

use crate::instagram;
use crate::server::http::{Request, Response};
use crate::server::response;

/// GET /admin/instagram/auth-url
/// Returns the Instagram OAuth login URL and step-by-step instructions for the admin.
pub fn auth_url(req: &Request, _p: &[String]) -> Response {
    let redirect = req.query("redirect_uri");
    match instagram::generate_auth_url(redirect) {
        Ok(data) => response::success(Some(data), "Instagram Auth URL generated", 200),
        Err(e) => response::error(&e, 400),
    }
}

/// POST /admin/instagram/exchange
/// Accepts `{ "code": "..." }` or `{ "access_token": "..." }` to link the account.
pub fn exchange(req: &Request, _p: &[String]) -> Response {
    let custom_redirect = req.query("redirect_uri");

    if let Some(code) = req.field_str("code") {
        if code.trim().is_empty() {
            return response::validation_field("code", "Parameter code tidak boleh kosong");
        }
        match instagram::execute_async(instagram::exchange_code_for_long_lived(
            &code,
            custom_redirect,
        )) {
            Ok(rec) => response::success(
                Some(json!(rec)),
                "Akun Instagram berhasil ditautkan dan token aktif 60 hari",
                200,
            ),
            Err(e) => response::error(&format!("Gagal menukar kode Instagram: {}", e), 400),
        }
    } else if let Some(raw_token) = req.field_str("access_token") {
        if raw_token.trim().is_empty() {
            return response::validation_field("access_token", "Access token tidak boleh kosong");
        }
        match instagram::save_token(&raw_token, Some(60 * 86400), None, None) {
            Ok(_) => match instagram::get_saved_token() {
                Ok(Some(rec)) => response::success(
                    Some(json!(rec)),
                    "Access token Instagram berhasil disimpan",
                    200,
                ),
                _ => response::success(None, "Access token Instagram berhasil disimpan", 200),
            },
            Err(e) => response::error(&format!("Gagal menyimpan token: {}", e), 500),
        }
    } else {
        response::validation_field(
            "code",
            "Harap kirimkan 'code' dari hasil redirect atau 'access_token' manual",
        )
    }
}

/// GET /admin/instagram/status
/// Returns current token status, expiry date, days left, and username.
pub fn status(_req: &Request, _p: &[String]) -> Response {
    match instagram::get_saved_token() {
        Ok(Some(rec)) => response::success(
            Some(json!({
                "connected": !rec.is_expired,
                "id": rec.id,
                "username": rec.username,
                "user_id": rec.user_id,
                "expires_at": rec.expires_at,
                "days_left": rec.days_left,
                "is_expired": rec.is_expired,
                "token_preview": if rec.access_token.len() > 10 {
                    format!("{}...{}", &rec.access_token[..6], &rec.access_token[rec.access_token.len() - 4..])
                } else {
                    "***".to_string()
                }
            })),
            "Status Instagram",
            200,
        ),
        Ok(None) => response::success(
            Some(json!({
                "connected": false,
                "message": "Belum ada akun Instagram yang terhubung. Buka auth-url untuk login."
            })),
            "Status Instagram",
            200,
        ),
        Err(e) => response::error(&e, 500),
    }
}

/// POST /admin/instagram/refresh
/// Manually triggers a 60-day token refresh before expiration.
pub fn refresh(_req: &Request, _p: &[String]) -> Response {
    match instagram::execute_async(instagram::refresh_active_token()) {
        Ok(rec) => response::success(
            Some(json!(rec)),
            "Token Instagram berhasil di-refresh dan diperpanjang 60 hari",
            200,
        ),
        Err(e) => response::error(&format!("Gagal me-refresh token: {}", e), 400),
    }
}

/// GET /instagram/feed
/// Public feed endpoint for web visitors. Cached for 15 minutes.
/// Query parameters:
/// - `limit`: number of items (default 12, max 50)
/// - `type`: 'all', 'reels', or 'image'
pub fn feed(req: &Request, _p: &[String]) -> Response {
    let limit = req
        .query("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(12)
        .min(50);
    let filter_type = req.query("type");

    match instagram::execute_async(instagram::get_feed(limit, filter_type)) {
        Ok(data) => response::ok(data),
        Err(e) => response::error(&e, 500),
    }
}

/// GET /instagram/feed/{id}
/// Public endpoint for a single media post detail.
pub fn show(_req: &Request, params: &[String]) -> Response {
    let media_id = match params.first() {
        Some(id) if !id.is_empty() => id,
        _ => return response::error("Media ID diperlukan", 400),
    };

    match instagram::execute_async(instagram::get_media_detail(media_id)) {
        Ok(data) => response::ok(data),
        Err(e) => response::error(&e, 404),
    }
}
