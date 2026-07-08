//! Admin members CRUD — port of `MemberController`. Members are addressed by
//! uuid.

use mysql::Value;
use serde_json::Value as Json;

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

const PHOTO_SUBDIR: &str = "img/members";

/// Return true if a row with `id` exists in `table` (for `exists:` validation).
fn fk_exists(table: &str, id: i64) -> Result<bool, mysql::Error> {
    let sql = format!("SELECT COUNT(*) FROM {} WHERE id = ?", table);
    Ok(db::query_scalar_i64(&sql, p(vec![Value::from(id)]))? > 0)
}

/// Validate the three foreign keys when supplied. Returns a 422 response on the
/// first invalid id, mirroring Laravel's `exists:` rules.
fn validate_fks(
    division_id: Option<i64>,
    position_id: Option<i64>,
    year_id: Option<i64>,
) -> Result<(), Response> {
    let checks = [
        ("division_id", "hmpstrpl_divisions", division_id),
        ("position_id", "hmpstrpl_positions", position_id),
        ("managementyear_id", "hmpstrpl_managementyears", year_id),
    ];
    for (field, table, maybe_id) in checks {
        if let Some(id) = maybe_id {
            match fk_exists(table, id) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(response::validation_field(
                        field,
                        &format!("The selected {} is invalid.", field),
                    ));
                }
                Err(e) => {
                    crate::log_err!("DB error: {}", e);
                    return Err(response::error("Server error", 500));
                }
            }
        }
    }
    Ok(())
}

fn find_full(uuid: &str) -> Result<Option<Json>, mysql::Error> {
    match db::query_one(
        "SELECT * FROM hmpstrpl_members WHERE uuid = ?",
        p(vec![Value::from(uuid)]),
    )? {
        Some(mut m) => {
            common::enrich_member(&mut m)?;
            Ok(Some(m))
        }
        None => Ok(None),
    }
}

/// GET /admin/members
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM hmpstrpl_members ORDER BY created_at DESC",
        p(vec![])
    ));
    db_try!(common::enrich_members(&mut rows));
    response::ok(Json::Array(rows))
}

/// POST /admin/members
pub fn store(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    if name.is_empty() {
        return response::validation_field("name", "The name field is required.");
    }
    let uuid = support::gen_uuid();
    let division_id = req.field_i64("division_id");
    let position_id = req.field_i64("position_id");
    let year_id = req.field_i64("managementyear_id");
    if let Err(resp) = validate_fks(division_id, position_id, year_id) {
        return resp;
    }
    let nim = req.field_str("nim").filter(|s| !s.is_empty());
    let photo = req
        .file("photo")
        .and_then(|f| support::store_upload(f, PHOTO_SUBDIR).ok());

    let (_, id) = db_try!(db::execute(
        "INSERT INTO hmpstrpl_members (uuid, nim, name, managementyear_id, division_id, position_id, photo, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, NOW(), NOW())",
        p(vec![
            Value::from(uuid),
            Value::from(nim),
            Value::from(name),
            Value::from(year_id),
            Value::from(division_id),
            Value::from(position_id),
            Value::from(photo),
        ]),
    ));
    let created = db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_members WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    let mut created = created.unwrap_or(Json::Null);
    if created.is_object() {
        db_try!(common::enrich_member(&mut created));
    }
    response::success(Some(created), "Member created successfully", 201)
}

/// GET /admin/members/{uuid}
pub fn show(_req: &Request, params: &[String]) -> Response {
    match db_try!(find_full(&params[0])) {
        Some(m) => response::ok(m),
        None => response::error("Member not found", 404),
    }
}

/// PUT /admin/members/{uuid}
pub fn update(req: &Request, params: &[String]) -> Response {
    let uuid = &params[0];
    let existing = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_members WHERE uuid = ?",
        p(vec![Value::from(uuid)])
    )) {
        Some(e) => e,
        None => return response::error("Member not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);

    // Validate any supplied foreign keys before touching the row.
    if let Err(resp) = validate_fks(
        req.field_i64("division_id"),
        req.field_i64("position_id"),
        req.field_i64("managementyear_id"),
    ) {
        return resp;
    }

    let mut sets: Vec<&str> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();

    if let Some(name) = req.field_str("name").filter(|s| !s.is_empty()) {
        sets.push("name = ?");
        binds.push(Value::from(name));
    }
    if let Some(nim) = req.field_str("nim").filter(|s| !s.is_empty()) {
        sets.push("nim = ?");
        binds.push(Value::from(nim));
    }
    if req.has_field("division_id") {
        sets.push("division_id = ?");
        binds.push(Value::from(req.field_i64("division_id")));
    }
    if req.has_field("position_id") {
        sets.push("position_id = ?");
        binds.push(Value::from(req.field_i64("position_id")));
    }
    if req.has_field("managementyear_id") {
        sets.push("managementyear_id = ?");
        binds.push(Value::from(req.field_i64("managementyear_id")));
    }
    if let Some(file) = req.file("photo") {
        if let Some(old) = existing.get("photo").and_then(|v| v.as_str()) {
            support::delete_upload(PHOTO_SUBDIR, old);
        }
        if let Ok(name) = support::store_upload(file, PHOTO_SUBDIR) {
            sets.push("photo = ?");
            binds.push(Value::from(name));
        }
    }

    sets.push("updated_at = NOW()");
    let sql = format!(
        "UPDATE hmpstrpl_members SET {} WHERE id = ?",
        sets.join(", ")
    );
    binds.push(Value::from(id));
    db_try!(db::execute(&sql, p(binds)));

    match db_try!(find_full(uuid)) {
        Some(m) => response::success(Some(m), "Member updated successfully", 200),
        None => response::error("Member not found", 404),
    }
}

/// DELETE /admin/members/{uuid}
pub fn destroy(_req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_members WHERE uuid = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(e) => e,
        None => return response::error("Member not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if let Some(photo) = existing.get("photo").and_then(|v| v.as_str()) {
        support::delete_upload(PHOTO_SUBDIR, photo);
    }
    db_try!(db::execute(
        "DELETE FROM hmpstrpl_members WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(None, "Member deleted successfully", 200)
}
