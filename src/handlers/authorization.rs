//! Authorization endpoints (Spatie permission tables) — port of
//! `AuthorizationController`.

use mysql::Value;
use serde_json::{json, Value as Json};

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;

const USER_MODEL: &str = "App\\\\Models\\\\User";

/// Reduce rows of `{name: ...}` to a JSON array of names.
fn names(rows: Vec<Json>) -> Json {
    Json::Array(
        rows.into_iter()
            .filter_map(|r| r.get("name").cloned())
            .collect(),
    )
}

fn role_names(user_id: i64) -> Result<Json, mysql::Error> {
    let rows = db::query_all(
        &format!(
            "SELECT r.name FROM roles r \
             JOIN model_has_roles mhr ON mhr.role_id = r.id \
             WHERE mhr.model_id = ? AND mhr.model_type = '{}'",
            USER_MODEL
        ),
        p(vec![Value::from(user_id)]),
    )?;
    Ok(names(rows))
}

fn permission_names(user_id: i64) -> Result<Json, mysql::Error> {
    let rows = db::query_all(
        &format!(
            "SELECT DISTINCT p.name FROM permissions p WHERE p.id IN ( \
               SELECT permission_id FROM model_has_permissions \
                 WHERE model_id = ? AND model_type = '{model}' \
               UNION \
               SELECT rhp.permission_id FROM role_has_permissions rhp \
                 JOIN model_has_roles mhr ON mhr.role_id = rhp.role_id \
                 WHERE mhr.model_id = ? AND mhr.model_type = '{model}' \
             )",
            model = USER_MODEL
        ),
        p(vec![Value::from(user_id), Value::from(user_id)]),
    )?;
    Ok(names(rows))
}

/// GET /admin/authorization
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let users = db_try!(db::query_all(
        "SELECT id, name, email FROM users ORDER BY created_at DESC",
        p(vec![])
    ));
    let mut out = Vec::new();
    for u in users {
        let id = common::obj_i64(&u, "id").unwrap_or(0);
        out.push(json!({
            "id": id,
            "name": u.get("name").cloned().unwrap_or(Json::Null),
            "email": u.get("email").cloned().unwrap_or(Json::Null),
            "roles": db_try!(role_names(id)),
            "permissions": db_try!(permission_names(id)),
        }));
    }
    response::ok(Json::Array(out))
}

/// GET /admin/authorization/roles
pub fn roles(_req: &Request, _p: &[String]) -> Response {
    let roles = db_try!(db::query_all("SELECT * FROM roles", p(vec![])));
    let mut out = Vec::new();
    for r in roles {
        let id = common::obj_i64(&r, "id").unwrap_or(0);
        let perms = db_try!(db::query_all(
            "SELECT p.name FROM permissions p \
             JOIN role_has_permissions rhp ON rhp.permission_id = p.id \
             WHERE rhp.role_id = ?",
            p(vec![Value::from(id)]),
        ));
        out.push(json!({
            "id": id,
            "name": r.get("name").cloned().unwrap_or(Json::Null),
            "permissions": names(perms),
        }));
    }
    response::ok(Json::Array(out))
}

/// GET /admin/authorization/permissions
pub fn permissions(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all("SELECT name FROM permissions", p(vec![])));
    response::ok(names(rows))
}

/// POST /admin/authorization/permissions
pub fn store_permission(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    if name.len() < 3 {
        return response::validation_field("name", "The name must be at least 3 characters.");
    }
    if db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM permissions WHERE name = ?", p(vec![Value::from(&name)]))) > 0 {
        return response::validation_field("name", "The name has already been taken.");
    }
    let (_, id) = db_try!(db::execute(
        "INSERT INTO permissions (name, guard_name, created_at, updated_at) VALUES (?, 'web', NOW(), NOW())",
        p(vec![Value::from(name)]),
    ));
    let row = db_try!(db::query_one("SELECT * FROM permissions WHERE id = ?", p(vec![Value::from(id)])));
    response::success(row, "Permission created successfully", 201)
}

/// DELETE /admin/authorization/permissions  (body: `{ "name": "..." }`)
pub fn destroy_permission(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    if name.is_empty() {
        return response::validation_field("name", "The name field is required.");
    }
    let existing = db_try!(db::query_one("SELECT id FROM permissions WHERE name = ?", p(vec![Value::from(&name)])));
    if let Some(row) = existing {
        let id = common::obj_i64(&row, "id").unwrap_or(0);
        db_try!(db::execute("DELETE FROM role_has_permissions WHERE permission_id = ?", p(vec![Value::from(id)])));
        db_try!(db::execute("DELETE FROM model_has_permissions WHERE permission_id = ?", p(vec![Value::from(id)])));
        db_try!(db::execute("DELETE FROM permissions WHERE id = ?", p(vec![Value::from(id)])));
    }
    response::success(None, "Permission deleted successfully", 200)
}

/// PUT /admin/users/{id}/roles  (body: `{ "roles": ["..."] }`)
pub fn assign_roles(req: &Request, params: &[String]) -> Response {
    let roles = match req.field_array("roles") {
        Some(r) => r.clone(),
        None => return response::validation_field("roles", "The roles field is required."),
    };
    let user = match db_try!(db::query_one("SELECT id, name FROM users WHERE id = ?", p(vec![Value::from(&params[0])]))) {
        Some(u) => u,
        None => return response::error("User not found", 404),
    };
    let uid = common::obj_i64(&user, "id").unwrap_or(0);

    // Resolve role names -> ids, validating existence.
    let mut role_ids: Vec<i64> = Vec::new();
    for r in &roles {
        let name = match r.as_str() {
            Some(s) => s,
            None => continue,
        };
        match db_try!(db::query_one("SELECT id FROM roles WHERE name = ?", p(vec![Value::from(name)]))) {
            Some(role) => role_ids.push(common::obj_i64(&role, "id").unwrap_or(0)),
            None => return response::validation_field("roles", "One or more roles do not exist."),
        }
    }

    // syncRoles: clear then re-attach.
    db_try!(db::execute(
        &format!("DELETE FROM model_has_roles WHERE model_id = ? AND model_type = '{}'", USER_MODEL),
        p(vec![Value::from(uid)]),
    ));
    for rid in role_ids {
        db_try!(db::execute(
            &format!("INSERT INTO model_has_roles (role_id, model_type, model_id) VALUES (?, '{}', ?)", USER_MODEL),
            p(vec![Value::from(rid), Value::from(uid)]),
        ));
    }

    response::success(
        Some(json!({
            "user": user.get("name").cloned().unwrap_or(Json::Null),
            "roles": db_try!(role_names(uid)),
        })),
        "Roles assigned successfully",
        200,
    )
}
