use mysql::Value;
use serde_json::Value as Json;

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;

fn enrich_graduation(g: &mut Json) -> Result<(), mysql::Error> {
    let my_id = common::obj_i64(g, "managementyear_id");
    let dv_id = common::obj_i64(g, "division_id");
    if let Some(obj) = g.as_object_mut() {
        obj.insert(
            "managementyear".into(),
            match my_id {
                Some(id) => db::query_one(
                    "SELECT * FROM hmpstrpl_managementyears WHERE id = ?",
                    p(vec![Value::from(id)]),
                )?
                .unwrap_or(Json::Null),
                None => Json::Null,
            },
        );
        obj.insert(
            "division".into(),
            match dv_id {
                Some(id) => db::query_one(
                    "SELECT * FROM hmpstrpl_divisions WHERE id = ?",
                    p(vec![Value::from(id)]),
                )?
                .unwrap_or(Json::Null),
                None => Json::Null,
            },
        );
    }
    Ok(())
}

fn enrich_graduations(list: &mut [Json]) -> Result<(), mysql::Error> {
    for g in list.iter_mut() {
        enrich_graduation(g)?;
    }
    Ok(())
}

fn find_full(id: i64) -> Result<Option<Json>, mysql::Error> {
    match db::query_one(
        "SELECT * FROM hmpstrpl_graduations WHERE id = ?",
        p(vec![Value::from(id)]),
    )? {
        Some(mut g) => {
            enrich_graduation(&mut g)?;
            Ok(Some(g))
        }
        None => Ok(None),
    }
}

/// Public: GET /graduations/check?nim=X&managementyear_id=Y
pub fn check(req: &Request, _p: &[String]) -> Response {
    let nim = match req.query("nim").filter(|s| !s.is_empty()) {
        Some(n) => n.to_string(),
        None => return response::validation_field("nim", "The nim query parameter is required."),
    };
    let year_id = match req
        .query("managementyear_id")
        .and_then(|s| s.parse::<i64>().ok())
    {
        Some(id) => id,
        None => {
            return response::validation_field(
                "managementyear_id",
                "The managementyear_id query parameter is required and must be numeric.",
            );
        }
    };

    let mut row = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_graduations WHERE nim = ? AND managementyear_id = ?",
        p(vec![Value::from(&nim), Value::from(year_id)])
    )) {
        Some(r) => r,
        None => {
            return response::ok(
                serde_json::json!({"found": false, "message": "Data kelulusan tidak ditemukan pada periode yang dipilih!"}),
            );
        }
    };

    db_try!(enrich_graduation(&mut row));
    response::ok(serde_json::json!({"found": true, "data": row}))
}

/// GET /admin/graduations
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM hmpstrpl_graduations ORDER BY accepted DESC, name ASC",
        p(vec![])
    ));
    db_try!(enrich_graduations(&mut rows));
    response::ok(Json::Array(rows))
}

/// POST /admin/graduations
pub fn store(req: &Request, _p: &[String]) -> Response {
    let nim = req.field_str("nim").unwrap_or_default();
    let name = req.field_str("name").unwrap_or_default();
    let managementyear_id = req.field_i64("managementyear_id");
    let division_id = req.field_i64("division_id");
    let role = req.field_str("role").unwrap_or_default();
    let accepted =
        req.has_field("accepted") && req.field_str("accepted").unwrap_or_default() == "true";

    let mut errors = serde_json::Map::new();
    if nim.is_empty() || nim.len() != 10 || !nim.chars().all(|c| c.is_ascii_digit()) {
        errors.insert(
            "nim".into(),
            serde_json::json!(["NIM harus 10 digit angka."]),
        );
    }
    if name.is_empty() {
        errors.insert(
            "name".into(),
            serde_json::json!["The name field is required."],
        );
    }
    if managementyear_id.is_none() {
        errors.insert(
            "managementyear_id".into(),
            serde_json::json!(["The managementyear_id field is required."]),
        );
    }
    if division_id.is_none() {
        errors.insert(
            "division_id".into(),
            serde_json::json!(["The division_id field is required."]),
        );
    }
    if !errors.is_empty() {
        return response::validation_error(Json::Object(errors));
    }

    let my_id = managementyear_id.unwrap();
    let dv_id = division_id.unwrap();

    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM hmpstrpl_managementyears WHERE id = ?",
        p(vec![Value::from(my_id)])
    )) == 0
    {
        return response::validation_field(
            "managementyear_id",
            "The selected managementyear_id is invalid.",
        );
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(dv_id)])
    )) == 0
    {
        return response::validation_field("division_id", "The selected division_id is invalid.");
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM hmpstrpl_graduations WHERE nim = ? AND managementyear_id = ?",
        p(vec![Value::from(&nim), Value::from(my_id)])
    )) > 0
    {
        return response::validation_field("nim", "NIM sudah terdaftar pada periode ini.");
    }

    let division_row = db_try!(db::query_one(
        "SELECT name, alias FROM hmpstrpl_divisions WHERE id = ?",
        p(vec![Value::from(dv_id)])
    ));
    let (div_name, div_alias) = match division_row {
        Some(ref r) => (
            r.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            r.get("alias").and_then(|v| v.as_str()).unwrap_or(""),
        ),
        None => ("", ""),
    };

    let (_, id) = db_try!(db::execute(
        "INSERT INTO hmpstrpl_graduations (managementyear_id, division_id, nim, name, role, `division`, alias, accepted, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, NOW(), NOW())",
        p(vec![
            Value::from(my_id),
            Value::from(dv_id),
            Value::from(nim),
            Value::from(name),
            Value::from(role),
            Value::from(div_name),
            Value::from(div_alias),
            Value::from(accepted as i64),
        ]),
    ));

    match db_try!(find_full(id as i64)) {
        Some(g) => response::success(Some(g), "Graduation record created successfully", 201),
        None => response::error("Graduation record not found after insert", 500),
    }
}

/// GET /admin/graduations/{id}
pub fn show(_req: &Request, params: &[String]) -> Response {
    let id: i64 = match params[0].parse() {
        Ok(id) => id,
        Err(_) => return response::error("Graduation record not found", 404),
    };
    match db_try!(find_full(id)) {
        Some(g) => response::ok(g),
        None => response::error("Graduation record not found", 404),
    }
}

/// PUT /admin/graduations/{id}
pub fn update(req: &Request, params: &[String]) -> Response {
    let id: i64 = match params[0].parse() {
        Ok(id) => id,
        Err(_) => return response::error("Graduation record not found", 404),
    };

    let existing = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_graduations WHERE id = ?",
        p(vec![Value::from(id)])
    )) {
        Some(r) => r,
        None => return response::error("Graduation record not found", 404),
    };

    let mut sets: Vec<&str> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();

    if let Some(nim) = req.field_str("nim").filter(|s| !s.is_empty()) {
        let my_id = common::obj_i64(&existing, "managementyear_id").unwrap_or(0);
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM hmpstrpl_graduations WHERE nim = ? AND managementyear_id = ? AND id <> ?",
            p(vec![Value::from(&nim), Value::from(my_id), Value::from(id)])
        )) > 0
        {
            return response::validation_field("nim", "NIM sudah terdaftar pada periode ini.");
        }
        sets.push("nim = ?");
        binds.push(Value::from(nim));
    }
    if let Some(name) = req.field_str("name").filter(|s| !s.is_empty()) {
        sets.push("name = ?");
        binds.push(Value::from(name));
    }
    if let Some(my_id) = req.field_i64("managementyear_id") {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM hmpstrpl_managementyears WHERE id = ?",
            p(vec![Value::from(my_id)])
        )) == 0
        {
            return response::validation_field(
                "managementyear_id",
                "The selected managementyear_id is invalid.",
            );
        }
        sets.push("managementyear_id = ?");
        binds.push(Value::from(my_id));
    }
    if let Some(dv_id) = req.field_i64("division_id") {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM hmpstrpl_divisions WHERE id = ?",
            p(vec![Value::from(dv_id)])
        )) == 0
        {
            return response::validation_field(
                "division_id",
                "The selected division_id is invalid.",
            );
        }
        let division_row = db_try!(db::query_one(
            "SELECT name, alias FROM hmpstrpl_divisions WHERE id = ?",
            p(vec![Value::from(dv_id)])
        ));
        if let Some(ref r) = division_row {
            sets.push("division_id = ?");
            binds.push(Value::from(dv_id));
            if let Some(dv_name) = r.get("name").and_then(|v| v.as_str()) {
                sets.push("`division` = ?");
                binds.push(Value::from(dv_name));
            }
            if let Some(dv_alias) = r.get("alias").and_then(|v| v.as_str()) {
                sets.push("alias = ?");
                binds.push(Value::from(dv_alias));
            }
        }
    }
    if let Some(role) = req.field_str("role") {
        sets.push("role = ?");
        binds.push(Value::from(role));
    }
    if req.has_field("accepted") {
        let acc = req.field_str("accepted").unwrap_or_default() == "true";
        sets.push("accepted = ?");
        binds.push(Value::from(acc as i64));
    }

    if !sets.is_empty() {
        sets.push("updated_at = NOW()");
        let sql = format!(
            "UPDATE hmpstrpl_graduations SET {} WHERE id = ?",
            sets.join(", ")
        );
        binds.push(Value::from(id));
        db_try!(db::execute(&sql, p(binds)));
    }

    match db_try!(find_full(id)) {
        Some(g) => response::success(Some(g), "Graduation record updated successfully", 200),
        None => response::error("Graduation record not found", 404),
    }
}

/// DELETE /admin/graduations/{id}
pub fn destroy(_req: &Request, params: &[String]) -> Response {
    let id: i64 = match params[0].parse() {
        Ok(id) => id,
        Err(_) => return response::error("Graduation record not found", 404),
    };
    let (affected, _) = db_try!(db::execute(
        "DELETE FROM hmpstrpl_graduations WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    if affected == 0 {
        return response::error("Graduation record not found", 404);
    }
    response::success(None, "Graduation record deleted successfully", 200)
}
