//! Admin users CRUD — port of `UserController`. Passwords are never returned.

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

/// Load a user's assigned roles (Spatie `model_has_roles`).
fn roles_of(user_id: i64) -> Result<Json, mysql::Error> {
    let rows = db::query_all(
        "SELECT r.* FROM roles r \
         JOIN model_has_roles mhr ON mhr.role_id = r.id \
         WHERE mhr.model_id = ? AND mhr.model_type = 'App\\\\Models\\\\User'",
        p(vec![Value::from(user_id)]),
    )?;
    Ok(Json::Array(rows))
}

fn with_roles(user: &mut Json) -> Result<(), mysql::Error> {
    if let Some(id) = common::obj_i64(user, "id") {
        let roles = roles_of(id)?;
        if let Some(obj) = user.as_object_mut() {
            obj.insert("roles".into(), roles);
        }
    }
    Ok(())
}

/// GET /admin/users
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let sql = format!("SELECT {} FROM users ORDER BY created_at DESC", USER_COLS);
    let mut rows = db_try!(db::query_all(&sql, p(vec![])));
    for row in rows.iter_mut() {
        db_try!(with_roles(row));
    }
    response::ok(Json::Array(rows))
}

/// POST /admin/users
pub fn store(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    let email = req.field_str("email").unwrap_or_default();
    let username = req.field_str("username").unwrap_or_default();
    let password = req.field_str("password").unwrap_or_default();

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
    if username.is_empty() {
        errors.insert(
            "username".into(),
            serde_json::json!(["The username field is required."]),
        );
    }
    if password.len() < 6 {
        errors.insert(
            "password".into(),
            serde_json::json!(["The password must be at least 6 characters."]),
        );
    }
    if !errors.is_empty() {
        return response::validation_error(Json::Object(errors));
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM users WHERE email = ?",
        p(vec![Value::from(&email)])
    )) > 0
    {
        return response::validation_field("email", "The email has already been taken.");
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM users WHERE username = ?",
        p(vec![Value::from(&username)])
    )) > 0
    {
        return response::validation_field("username", "The username has already been taken.");
    }

    let hashed = support::hash_password(&password);
    let bio = req.field_str("bio");
    let userimg = req
        .file("userimg")
        .and_then(|f| support::store_upload(f, AVATAR_SUBDIR).ok());

    let (_, id) = db_try!(db::execute(
        "INSERT INTO users (name, email, username, password, bio, userimg, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, NOW(), NOW())",
        p(vec![
            Value::from(name),
            Value::from(email),
            Value::from(username),
            Value::from(hashed),
            Value::from(bio),
            Value::from(userimg),
        ]),
    ));
    let sql = format!("SELECT {} FROM users WHERE id = ?", USER_COLS);
    let row = db_try!(db::query_one(&sql, p(vec![Value::from(id)])));
    response::success(row, "User created successfully", 201)
}

/// GET /admin/users/{id}
pub fn show(_req: &Request, params: &[String]) -> Response {
    let sql = format!("SELECT {} FROM users WHERE id = ?", USER_COLS);
    let mut row = match db_try!(db::query_one(&sql, p(vec![Value::from(&params[0])]))) {
        Some(r) => r,
        None => return response::error("User not found", 404),
    };
    db_try!(with_roles(&mut row));
    response::ok(row)
}

/// PUT /admin/users/{id}
pub fn update(req: &Request, params: &[String]) -> Response {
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
    if let Some(password) = req.field_str("password").filter(|s| !s.is_empty()) {
        sets.push("password = ?");
        binds.push(Value::from(support::hash_password(&password)));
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
    response::success(row, "User updated successfully", 200)
}

/// DELETE /admin/users/{id}
pub fn destroy(_req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM users WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("User not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if let Some(img) = existing.get("userimg").and_then(|v| v.as_str()) {
        if !img.starts_with("http") {
            support::delete_upload(AVATAR_SUBDIR, img);
        }
    }
    db_try!(db::execute(
        "DELETE FROM users WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(None, "User deleted successfully", 200)
}
