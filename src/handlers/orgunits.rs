//! Admin CRUD for the organisation structure lookup tables: divisions,
//! management years and positions. Ports `DivisionController`,
//! `ManagementYearController` and `PositionController`.

use mysql::Value;
use serde_json::Value as Json;

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;

fn member_count(column: &str, id: i64) -> Result<i64, mysql::Error> {
    let sql = format!("SELECT COUNT(*) FROM hmpstrpl_members WHERE {} = ?", column);
    db::query_scalar_i64(&sql, p(vec![Value::from(id)]))
}

fn graduation_count(column: &str, id: i64) -> Result<i64, mysql::Error> {
    let sql = format!(
        "SELECT COUNT(*) FROM hmpstrpl_graduations WHERE {} = ?",
        column
    );
    db::query_scalar_i64(&sql, p(vec![Value::from(id)]))
}

// ===========================================================================
// Divisions
// ===========================================================================

/// GET /admin/divisions
pub fn divisions_index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM hmpstrpl_divisions ORDER BY created_at DESC",
        p(vec![])
    ));
    for row in rows.iter_mut() {
        if let Some(id) = common::obj_i64(row, "id") {
            let c = db_try!(member_count("division_id", id));
            common::insert_count(row, "members_count", c);
        }
    }
    response::ok(Json::Array(rows))
}

/// POST /admin/divisions
pub fn divisions_store(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    let alias = req.field_str("alias").unwrap_or_default();
    if name.is_empty() {
        return response::validation_field("name", "The name field is required.");
    }
    if alias.is_empty() {
        return response::validation_field("alias", "The alias field is required.");
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM hmpstrpl_divisions WHERE alias = ?",
        p(vec![Value::from(&alias)])
    )) > 0
    {
        return response::validation_field("alias", "The alias has already been taken.");
    }
    let (_, id) = db_try!(db::execute(
        "INSERT INTO hmpstrpl_divisions (name, alias, created_at, updated_at) VALUES (?, ?, NOW(), NOW())",
        p(vec![Value::from(name), Value::from(alias)]),
    ));
    let row = db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Division created successfully", 201)
}

/// GET /admin/divisions/{id}
pub fn divisions_show(_req: &Request, params: &[String]) -> Response {
    let mut row = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Division not found", 404),
    };
    if let Some(id) = common::obj_i64(&row, "id") {
        let c = db_try!(member_count("division_id", id));
        common::insert_count(&mut row, "members_count", c);
    }
    response::ok(row)
}

/// PUT /admin/divisions/{id}
pub fn divisions_update(req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Division not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);

    let mut sets: Vec<&str> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();
    if let Some(name) = req.field_str("name").filter(|s| !s.is_empty()) {
        sets.push("name = ?");
        binds.push(Value::from(name));
    }
    if let Some(alias) = req.field_str("alias").filter(|s| !s.is_empty()) {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM hmpstrpl_divisions WHERE alias = ? AND id <> ?",
            p(vec![Value::from(&alias), Value::from(id)]),
        )) > 0
        {
            return response::validation_field("alias", "The alias has already been taken.");
        }
        sets.push("alias = ?");
        binds.push(Value::from(alias));
    }
    // Mirrors PHP: slug is reset to null on update.
    sets.push("slug = NULL");
    sets.push("updated_at = NOW()");
    let sql = format!(
        "UPDATE hmpstrpl_divisions SET {} WHERE id = ?",
        sets.join(", ")
    );
    binds.push(Value::from(id));
    db_try!(db::execute(&sql, p(binds)));

    let row = db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Division updated successfully", 200)
}

/// DELETE /admin/divisions/{id}
pub fn divisions_destroy(_req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT id FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Division not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if db_try!(member_count("division_id", id)) > 0 {
        return response::error("Cannot delete division with existing members", 409);
    }
    db_try!(db::execute(
        "DELETE FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(None, "Division deleted successfully", 200)
}

// ===========================================================================
// Management years
// ===========================================================================

/// GET /admin/management-years
pub fn years_index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM hmpstrpl_managementyears ORDER BY created_at DESC",
        p(vec![])
    ));
    for row in rows.iter_mut() {
        if let Some(id) = common::obj_i64(row, "id") {
            let c = db_try!(member_count("managementyear_id", id));
            common::insert_count(row, "members_count", c);
        }
    }
    response::ok(Json::Array(rows))
}

/// POST /admin/management-years
pub fn years_store(req: &Request, _p: &[String]) -> Response {
    let start = req.field_i64("start_year");
    let end = req.field_i64("end_year");
    let (start, end) = match (start, end) {
        (Some(s), Some(e)) => (s, e),
        _ => {
            return response::validation_field(
                "start_year",
                "The start_year and end_year fields are required.",
            );
        }
    };
    if !(2000..=2100).contains(&start) {
        return response::validation_field(
            "start_year",
            "The start_year must be between 2000 and 2100.",
        );
    }
    if !(2000..=2100).contains(&end) || end <= start {
        return response::validation_field(
            "end_year",
            "The end_year must be greater than start_year.",
        );
    }
    let slug = format!("{}-{}", start, end);
    let wa_link = req
        .field_str("whatsapp_group_link")
        .filter(|s| !s.is_empty());
    let (_, id) = db_try!(db::execute(
        "INSERT INTO hmpstrpl_managementyears (start_year, end_year, slug, whatsapp_group_link, created_at, updated_at) VALUES (?, ?, ?, ?, NOW(), NOW())",
        p(vec![
            Value::from(start),
            Value::from(end),
            Value::from(slug),
            Value::from(wa_link),
        ]),
    ));
    let row = db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_managementyears WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Management year created successfully", 201)
}

/// GET /admin/management-years/{id}
pub fn years_show(_req: &Request, params: &[String]) -> Response {
    let mut row = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_managementyears WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Management year not found", 404),
    };
    if let Some(id) = common::obj_i64(&row, "id") {
        let c = db_try!(member_count("managementyear_id", id));
        common::insert_count(&mut row, "members_count", c);
    }
    response::ok(row)
}

/// PUT /admin/management-years/{id}
pub fn years_update(req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_managementyears WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Management year not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    let cur_start = common::obj_i64(&existing, "start_year").unwrap_or(0);
    let cur_end = common::obj_i64(&existing, "end_year").unwrap_or(0);

    let start = req.field_i64("start_year").unwrap_or(cur_start);
    let end = req.field_i64("end_year").unwrap_or(cur_end);
    if req.has_field("start_year") && !(2000..=2100).contains(&start) {
        return response::validation_field(
            "start_year",
            "The start_year must be between 2000 and 2100.",
        );
    }
    if req.has_field("end_year") && (!(2000..=2100).contains(&end) || end <= start) {
        return response::validation_field(
            "end_year",
            "The end_year must be greater than start_year.",
        );
    }
    let slug = format!("{}-{}", start, end);
    let mut sets = vec!["start_year = ?", "end_year = ?", "slug = ?"];
    let mut binds = vec![Value::from(start), Value::from(end), Value::from(slug)];
    if let Some(wa) = req.field_str("whatsapp_group_link") {
        sets.push("whatsapp_group_link = ?");
        binds.push(Value::from(wa));
    }
    sets.push("updated_at = NOW()");
    binds.push(Value::from(id));
    let sql = format!(
        "UPDATE hmpstrpl_managementyears SET {} WHERE id = ?",
        sets.join(", ")
    );
    db_try!(db::execute(&sql, p(binds)));
    let row = db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_managementyears WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Management year updated successfully", 200)
}

/// DELETE /admin/management-years/{id}
pub fn years_destroy(_req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT id FROM hmpstrpl_managementyears WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Management year not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if db_try!(member_count("managementyear_id", id)) > 0
        || db_try!(graduation_count("managementyear_id", id)) > 0
    {
        return response::error(
            "Cannot delete management year with existing members or graduations",
            409,
        );
    }
    db_try!(db::execute(
        "DELETE FROM hmpstrpl_managementyears WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(None, "Management year deleted successfully", 200)
}

// ===========================================================================
// Positions
// ===========================================================================

/// GET /admin/positions
pub fn positions_index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM hmpstrpl_positions ORDER BY created_at DESC",
        p(vec![])
    ));
    for row in rows.iter_mut() {
        if let Some(id) = common::obj_i64(row, "id") {
            let c = db_try!(member_count("position_id", id));
            common::insert_count(row, "members_count", c);
        }
    }
    response::ok(Json::Array(rows))
}

/// POST /admin/positions
pub fn positions_store(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    if name.is_empty() {
        return response::validation_field("name", "The name field is required.");
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM hmpstrpl_positions WHERE name = ?",
        p(vec![Value::from(&name)])
    )) > 0
    {
        return response::validation_field("name", "The name has already been taken.");
    }
    let (_, id) = db_try!(db::execute(
        "INSERT INTO hmpstrpl_positions (name, created_at, updated_at) VALUES (?, NOW(), NOW())",
        p(vec![Value::from(name)]),
    ));
    let row = db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_positions WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Position created successfully", 201)
}

/// GET /admin/positions/{id}
pub fn positions_show(_req: &Request, params: &[String]) -> Response {
    let mut row = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_positions WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Position not found", 404),
    };
    if let Some(id) = common::obj_i64(&row, "id") {
        let c = db_try!(member_count("position_id", id));
        common::insert_count(&mut row, "members_count", c);
    }
    response::ok(row)
}

/// PUT /admin/positions/{id}
pub fn positions_update(req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_positions WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Position not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if let Some(name) = req.field_str("name").filter(|s| !s.is_empty()) {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM hmpstrpl_positions WHERE name = ? AND id <> ?",
            p(vec![Value::from(&name), Value::from(id)]),
        )) > 0
        {
            return response::validation_field("name", "The name has already been taken.");
        }
        db_try!(db::execute(
            "UPDATE hmpstrpl_positions SET name = ?, updated_at = NOW() WHERE id = ?",
            p(vec![Value::from(name), Value::from(id)]),
        ));
    }
    let row = db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_positions WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Position updated successfully", 200)
}

/// DELETE /admin/positions/{id}
pub fn positions_destroy(_req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT id FROM hmpstrpl_positions WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Position not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if db_try!(member_count("position_id", id)) > 0 {
        return response::error("Cannot delete position with existing members", 409);
    }
    db_try!(db::execute(
        "DELETE FROM hmpstrpl_positions WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(None, "Position deleted successfully", 200)
}
