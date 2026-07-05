//! Smaller resources grouped together: contacts, forms, settings and profile.
//! Ports `ContactController`, `FormController`, `SettingsController` and
//! `ProfileController`.

use mysql::Value;
use serde_json::Value as Json;

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

const AVATAR_SUBDIR: &str = "img/avatars";
const USER_COLS: &str =
    "id, name, email, username, userimg, bio, email_verified_at, created_at, updated_at";

fn looks_like_email(s: &str) -> bool {
    let parts: Vec<&str> = s.split('@').collect();
    parts.len() == 2 && !parts[0].is_empty() && parts[1].contains('.')
}

// ===========================================================================
// Dashboard stats
// ===========================================================================

/// GET /admin/stats — aggregate counts for the admin dashboard cards.
/// Shape matches the frontend `AdminStats` interface.
pub fn stats(_req: &Request, _p: &[String]) -> Response {
    let total_posts = db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM posts", p(vec![])));
    let total_members = db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM hmpstrpl_members", p(vec![])));
    let total_divisions = db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM hmpstrpl_divisions", p(vec![])));
    let total_inbox = db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM contacts", p(vec![])));

    // Active period = most recent management year's slug.
    let active_period = db_try!(db::query_one(
        "SELECT slug FROM hmpstrpl_managementyears ORDER BY end_year DESC, id DESC LIMIT 1",
        p(vec![]),
    ))
    .and_then(|r| r.get("slug").and_then(|v| v.as_str()).map(str::to_string))
    .unwrap_or_default();

    response::ok(serde_json::json!({
        "totalPosts": total_posts,
        "totalMembers": total_members,
        "totalDivisions": total_divisions,
        "totalInbox": total_inbox,
        "activePeriod": active_period,
    }))
}

// ===========================================================================
// Contacts
// ===========================================================================

/// POST /contact (public). NOTE: the `contacts` table has no `phone` column, so
/// that input is accepted but not stored.
pub fn contact_store(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    let email = req.field_str("email").unwrap_or_default();
    let subject = req.field_str("subject").unwrap_or_default();
    let message = req.field_str("message").unwrap_or_default();

    let mut errors = serde_json::Map::new();
    if name.is_empty() {
        errors.insert(
            "name".into(),
            serde_json::json!(["The name field is required."]),
        );
    }
    if email.is_empty() || !looks_like_email(&email) {
        errors.insert(
            "email".into(),
            serde_json::json!(["The email must be a valid email address."]),
        );
    }
    if subject.is_empty() {
        errors.insert(
            "subject".into(),
            serde_json::json!(["The subject field is required."]),
        );
    }
    if message.is_empty() {
        errors.insert(
            "message".into(),
            serde_json::json!(["The message field is required."]),
        );
    }
    if !errors.is_empty() {
        return response::validation_error(Json::Object(errors));
    }

    let (_, id) = db_try!(db::execute(
        "INSERT INTO contacts (name, email, subject, message, created_at, updated_at) \
         VALUES (?, ?, ?, ?, NOW(), NOW())",
        p(vec![
            Value::from(name),
            Value::from(email),
            Value::from(subject),
            Value::from(message)
        ]),
    ));
    let row = db_try!(db::query_one(
        "SELECT * FROM contacts WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Message sent successfully", 201)
}

/// GET /admin/contacts
pub fn contacts_index(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all(
        "SELECT * FROM contacts ORDER BY created_at DESC",
        p(vec![])
    ));
    response::ok(Json::Array(rows))
}

/// GET /admin/contacts/{id}
pub fn contacts_show(_req: &Request, params: &[String]) -> Response {
    match db_try!(db::query_one(
        "SELECT * FROM contacts WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => response::ok(r),
        None => response::error("Contact not found", 404),
    }
}

/// DELETE /admin/contacts/{id}
pub fn contacts_destroy(_req: &Request, params: &[String]) -> Response {
    let (affected, _) = db_try!(db::execute(
        "DELETE FROM contacts WHERE id = ?",
        p(vec![Value::from(&params[0])])
    ));
    if affected == 0 {
        return response::error("Contact not found", 404);
    }
    response::success(None, "Contact message deleted successfully", 200)
}

// ===========================================================================
// Forms
// ===========================================================================

/// GET /admin/forms
pub fn forms_index(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all(
        "SELECT * FROM forms ORDER BY created_at DESC",
        p(vec![])
    ));
    response::ok(Json::Array(rows))
}

/// GET /admin/forms/{id}
pub fn forms_show(_req: &Request, params: &[String]) -> Response {
    match db_try!(db::query_one(
        "SELECT * FROM forms WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => response::ok(r),
        None => response::error("Form not found", 404),
    }
}

/// DELETE /admin/forms/{id}
pub fn forms_destroy(_req: &Request, params: &[String]) -> Response {
    let (affected, _) = db_try!(db::execute(
        "DELETE FROM forms WHERE id = ?",
        p(vec![Value::from(&params[0])])
    ));
    if affected == 0 {
        return response::error("Form not found", 404);
    }
    response::success(None, "Form submission deleted successfully", 200)
}

// ===========================================================================
// Settings (`key` is a reserved word — always backticked)
// ===========================================================================

/// GET /admin/settings
pub fn settings_index(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all(
        "SELECT id, `key`, value, created_at, updated_at FROM settings",
        p(vec![])
    ));
    response::ok(Json::Array(rows))
}

/// POST /admin/settings
pub fn settings_store(req: &Request, _p: &[String]) -> Response {
    let key = req.field_str("key").unwrap_or_default();
    let value = req.field_str("value").unwrap_or_default();
    if key.is_empty() {
        return response::validation_field("key", "The key field is required.");
    }
    if value.is_empty() {
        return response::validation_field("value", "The value field is required.");
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM settings WHERE `key` = ?",
        p(vec![Value::from(&key)])
    )) > 0
    {
        return response::validation_field("key", "The key has already been taken.");
    }
    let (_, id) = db_try!(db::execute(
        "INSERT INTO settings (`key`, value, created_at, updated_at) VALUES (?, ?, NOW(), NOW())",
        p(vec![Value::from(key), Value::from(value)]),
    ));
    let row = db_try!(db::query_one(
        "SELECT id, `key`, value, created_at, updated_at FROM settings WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Setting created successfully", 201)
}

/// GET /admin/settings/{id}
pub fn settings_show(_req: &Request, params: &[String]) -> Response {
    match db_try!(db::query_one(
        "SELECT id, `key`, value, created_at, updated_at FROM settings WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => response::ok(r),
        None => response::error("Setting not found", 404),
    }
}

/// PUT /admin/settings/{id}
pub fn settings_update(req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM settings WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Setting not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);

    let mut sets: Vec<&str> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();
    if let Some(key) = req.field_str("key").filter(|s| !s.is_empty()) {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM settings WHERE `key` = ? AND id <> ?",
            p(vec![Value::from(&key), Value::from(id)])
        )) > 0
        {
            return response::validation_field("key", "The key has already been taken.");
        }
        sets.push("`key` = ?");
        binds.push(Value::from(key));
    }
    if req.has_field("value") {
        sets.push("value = ?");
        binds.push(Value::from(req.field_str("value")));
    }
    if !sets.is_empty() {
        sets.push("updated_at = NOW()");
        let sql = format!("UPDATE settings SET {} WHERE id = ?", sets.join(", "));
        binds.push(Value::from(id));
        db_try!(db::execute(&sql, p(binds)));
    }
    let row = db_try!(db::query_one(
        "SELECT id, `key`, value, created_at, updated_at FROM settings WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Setting updated successfully", 200)
}

/// DELETE /admin/settings/{id}
pub fn settings_destroy(_req: &Request, params: &[String]) -> Response {
    let (affected, _) = db_try!(db::execute(
        "DELETE FROM settings WHERE id = ?",
        p(vec![Value::from(&params[0])])
    ));
    if affected == 0 {
        return response::error("Setting not found", 404);
    }
    response::success(None, "Setting deleted successfully", 200)
}

// ===========================================================================
// Profile
// ===========================================================================

/// GET /admin/profile/{id}
pub fn profile_show(_req: &Request, params: &[String]) -> Response {
    let sql = format!("SELECT {} FROM users WHERE id = ?", USER_COLS);
    match db_try!(db::query_one(&sql, p(vec![Value::from(&params[0])]))) {
        Some(r) => response::ok(r),
        None => response::error("User not found", 404),
    }
}

/// PUT /admin/profile/{id}
pub fn profile_update(req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM users WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("User not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);

    let mut sets: Vec<&str> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();
    if let Some(name) = req.field_str("name").filter(|s| !s.is_empty()) {
        sets.push("name = ?");
        binds.push(Value::from(name));
    }
    if let Some(email) = req.field_str("email").filter(|s| !s.is_empty()) {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM users WHERE email = ? AND id <> ?",
            p(vec![Value::from(&email), Value::from(id)])
        )) > 0
        {
            return response::validation_field("email", "The email has already been taken.");
        }
        sets.push("email = ?");
        binds.push(Value::from(email));
    }
    if let Some(username) = req.field_str("username").filter(|s| !s.is_empty()) {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM users WHERE username = ? AND id <> ?",
            p(vec![Value::from(&username), Value::from(id)])
        )) > 0
        {
            return response::validation_field("username", "The username has already been taken.");
        }
        sets.push("username = ?");
        binds.push(Value::from(username));
    }
    if req.has_field("bio") {
        sets.push("bio = ?");
        binds.push(Value::from(req.field_str("bio")));
    }
    if let Some(file) = req.file("userimg") {
        if let Some(old) = existing.get("userimg").and_then(|v| v.as_str()) {
            if !old.starts_with("http") {
                support::delete_upload(AVATAR_SUBDIR, old);
            }
        }
        if let Ok(name) = support::store_upload(file, AVATAR_SUBDIR) {
            sets.push("userimg = ?");
            binds.push(Value::from(name));
        }
    }
    if !sets.is_empty() {
        sets.push("updated_at = NOW()");
        let sql = format!("UPDATE users SET {} WHERE id = ?", sets.join(", "));
        binds.push(Value::from(id));
        db_try!(db::execute(&sql, p(binds)));
    }
    let sql = format!("SELECT {} FROM users WHERE id = ?", USER_COLS);
    let row = db_try!(db::query_one(&sql, p(vec![Value::from(id)])));
    response::success(row, "Profile updated successfully", 200)
}

/// PUT /admin/profile/{id}/password
pub fn profile_password(req: &Request, params: &[String]) -> Response {
    let current = req.field_str("current_password").unwrap_or_default();
    let new_password = req.field_str("new_password").unwrap_or_default();
    if current.is_empty() {
        return response::validation_field(
            "current_password",
            "The current_password field is required.",
        );
    }
    if new_password.len() < 8 {
        return response::validation_field(
            "new_password",
            "The new_password must be at least 8 characters.",
        );
    }
    let user = match db_try!(db::query_one(
        "SELECT * FROM users WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(u) => u,
        None => return response::error("User not found", 404),
    };
    let id = common::obj_i64(&user, "id").unwrap_or(0);
    let hash = user.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if !support::verify_password(&current, hash) {
        return response::error("Current password is incorrect", 422);
    }
    let hashed = support::hash_password(&new_password);
    db_try!(db::execute(
        "UPDATE users SET password = ?, updated_at = NOW() WHERE id = ?",
        p(vec![Value::from(hashed), Value::from(id)])
    ));
    response::success(None, "Password updated successfully", 200)
}
