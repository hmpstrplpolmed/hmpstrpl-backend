//! Authentication endpoints — port of `AuthController`. Tokens follow Sanctum's
//! `{id}|{plaintext}` format with the SHA-256 of the plaintext stored in
//! `personal_access_tokens`.

use mysql::Value;
use serde_json::json;

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::p;
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

fn looks_like_email(s: &str) -> bool {
    let parts: Vec<&str> = s.split('@').collect();
    parts.len() == 2 && !parts[0].is_empty() && parts[1].contains('.')
}

/// Create a personal access token, returning the Sanctum plaintext token.
fn create_token(user_id: i64) -> Result<String, mysql::Error> {
    let plain = support::rand_hex(20); // 40 hex chars
    let hashed = support::token_hash(&plain);
    let (_, id) = db::execute(
        "INSERT INTO personal_access_tokens \
         (tokenable_type, tokenable_id, name, token, abilities, created_at, updated_at) \
         VALUES ('App\\\\Models\\\\User', ?, 'api-token', ?, '[\"*\"]', NOW(), NOW())",
        p(vec![Value::from(user_id), Value::from(hashed)]),
    )?;
    Ok(format!("{}|{}", id, plain))
}

/// POST /auth/login
pub fn login(req: &Request, _p: &[String]) -> Response {
    let email = req.field_str("email").unwrap_or_default();
    let password = req.field_str("password").unwrap_or_default();

    let mut errors = serde_json::Map::new();
    if email.is_empty() || !looks_like_email(&email) {
        errors.insert("email".into(), json!(["The email field is required."]));
    }
    if password.is_empty() {
        errors.insert("password".into(), json!(["The password field is required."]));
    }
    if !errors.is_empty() {
        return response::validation_error(serde_json::Value::Object(errors));
    }

    let user = db_try!(db::query_one(
        "SELECT * FROM users WHERE email = ?",
        p(vec![Value::from(&email)]),
    ));
    let user = match user {
        Some(u) => u,
        None => return response::validation_field("email", "The provided credentials are incorrect."),
    };
    let hash = user.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if !support::verify_password(&password, hash) {
        return response::validation_field("email", "The provided credentials are incorrect.");
    }

    let uid = user.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let token = db_try!(create_token(uid));
    let public = db_try!(crate::handlers::common::user_public(uid));
    response::success(Some(json!({ "user": public, "token": token })), "Login successful", 200)
}

/// POST /auth/register
pub fn register(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    let email = req.field_str("email").unwrap_or_default();
    let username = req.field_str("username").unwrap_or_default();
    let password = req.field_str("password").unwrap_or_default();

    let mut errors = serde_json::Map::new();
    if name.is_empty() {
        errors.insert("name".into(), json!(["The name field is required."]));
    }
    if email.is_empty() || !looks_like_email(&email) {
        errors.insert("email".into(), json!(["The email field must be a valid email address."]));
    }
    if username.is_empty() {
        errors.insert("username".into(), json!(["The username field is required."]));
    }
    if password.len() < 6 {
        errors.insert("password".into(), json!(["The password field must be at least 6 characters."]));
    }
    if !errors.is_empty() {
        return response::validation_error(serde_json::Value::Object(errors));
    }

    // Uniqueness checks.
    if db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM users WHERE email = ?", p(vec![Value::from(&email)]))) > 0 {
        return response::validation_field("email", "The email has already been taken.");
    }
    if db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM users WHERE username = ?", p(vec![Value::from(&username)]))) > 0 {
        return response::validation_field("username", "The username has already been taken.");
    }

    let hashed = support::hash_password(&password);
    let (_, uid) = db_try!(db::execute(
        "INSERT INTO users (name, email, username, password, created_at, updated_at) \
         VALUES (?, ?, ?, ?, NOW(), NOW())",
        p(vec![
            Value::from(&name),
            Value::from(&email),
            Value::from(&username),
            Value::from(&hashed),
        ]),
    ));

    let token = db_try!(create_token(uid as i64));
    let public = db_try!(crate::handlers::common::user_public(uid as i64));
    response::success(Some(json!({ "user": public, "token": token })), "Registration successful", 201)
}

/// POST /auth/logout — deletes the presented token.
pub fn logout(req: &Request, _p: &[String]) -> Response {
    if let Some(auth) = req.header("authorization") {
        if let Some((id, plain)) = support::parse_bearer(auth) {
            let hashed = support::token_hash(&plain);
            db_try!(db::execute(
                "DELETE FROM personal_access_tokens WHERE id = ? AND token = ?",
                p(vec![Value::from(id), Value::from(hashed)]),
            ));
        }
    }
    response::success(None, "Logged out successfully", 200)
}
