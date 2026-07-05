//! Admin media library — port of `MediaLibraryController`.

use mysql::Value;
use serde_json::Value as Json;

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

const SUBDIR: &str = "img/media";

/// GET /admin/media
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all("SELECT * FROM media_libraries ORDER BY created_at DESC", p(vec![])));
    response::ok(Json::Array(rows))
}

/// POST /admin/media — multipart upload under field `upload`.
pub fn store(req: &Request, _p: &[String]) -> Response {
    let file = match req.file("upload") {
        Some(f) => f,
        None => return response::validation_field("upload", "The upload field is required."),
    };
    let filename = match support::store_upload(file, SUBDIR) {
        Ok(name) => name,
        Err(e) => {
            crate::log_err!("upload failed: {}", e);
            return response::error("Failed to store uploaded file", 500);
        }
    };
    let (_, id) = db_try!(db::execute(
        "INSERT INTO media_libraries (filename, created_at, updated_at) VALUES (?, NOW(), NOW())",
        p(vec![Value::from(filename)]),
    ));
    let row = db_try!(db::query_one("SELECT * FROM media_libraries WHERE id = ?", p(vec![Value::from(id)])));
    response::success(row, "File uploaded successfully", 201)
}

/// DELETE /admin/media/{id}
pub fn destroy(_req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one("SELECT * FROM media_libraries WHERE id = ?", p(vec![Value::from(&params[0])]))) {
        Some(r) => r,
        None => return response::error("File not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if let Some(fname) = existing.get("filename").and_then(|v| v.as_str()) {
        support::delete_upload(SUBDIR, fname);
    }
    db_try!(db::execute("DELETE FROM media_libraries WHERE id = ?", p(vec![Value::from(id)])));
    response::success(None, "File deleted successfully", 200)
}
