//! Admin pages CRUD — port of `PageController`.

use mysql::Value;
use serde_json::Value as Json;

use crate::config;
use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

const IMG_SUBDIR: &str = "img/pages";

fn find_full(uuid: &str) -> Result<Option<Json>, mysql::Error> {
    match db::query_one("SELECT * FROM pages WHERE uuid = ?", p(vec![Value::from(uuid)]))? {
        Some(mut page) => {
            common::enrich_page(&mut page)?;
            Ok(Some(page))
        }
        None => Ok(None),
    }
}

/// GET /admin/pages
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all("SELECT * FROM pages ORDER BY created_at DESC", p(vec![])));
    db_try!(common::enrich_pages(&mut rows));
    response::ok(Json::Array(rows))
}

/// POST /admin/pages
pub fn store(req: &Request, _p: &[String]) -> Response {
    let title = req.field_str("title").unwrap_or_default();
    let body = req.field_str("body").unwrap_or_default();
    if title.is_empty() {
        return response::validation_field("title", "The title field is required.");
    }
    if body.is_empty() {
        return response::validation_field("body", "The body field is required.");
    }

    let slug = req.field_str("slug").filter(|s| !s.is_empty()).unwrap_or_else(|| support::slugify(&title));
    if db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM pages WHERE slug = ?", p(vec![Value::from(&slug)]))) > 0 {
        return response::validation_field("slug", "The slug has already been taken.");
    }

    let uuid = support::gen_uuid();
    let excerpt = req.field_str("excerpt");
    let user_id = req.field_i64("user_id").unwrap_or(config::default_user_id());
    let featured = req.file("featured_img").and_then(|f| support::store_upload(f, IMG_SUBDIR).ok());

    let published = req.field_str("published_at").filter(|s| !s.is_empty());
    let (pub_expr, pub_bind): (&str, Option<Value>) = match &published {
        Some(v) => ("?", Some(Value::from(v.clone()))),
        None => ("NOW()", None),
    };

    let sql = format!(
        "INSERT INTO pages (uuid, title, slug, body, excerpt, user_id, featured_img, views, \
         published_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, 0, {}, NOW(), NOW())",
        pub_expr
    );
    let mut binds = vec![
        Value::from(uuid),
        Value::from(title),
        Value::from(slug),
        Value::from(body),
        Value::from(excerpt),
        Value::from(user_id),
        Value::from(featured),
    ];
    if let Some(b) = pub_bind {
        binds.push(b);
    }
    let (_, id) = db_try!(db::execute(&sql, p(binds)));

    let created = db_try!(db::query_one("SELECT * FROM pages WHERE id = ?", p(vec![Value::from(id)])));
    let mut created = created.unwrap_or(Json::Null);
    if created.is_object() {
        db_try!(common::enrich_page(&mut created));
    }
    response::success(Some(created), "Page created successfully", 201)
}

/// GET /admin/pages/{uuid}
pub fn show(_req: &Request, params: &[String]) -> Response {
    match db_try!(find_full(&params[0])) {
        Some(page) => response::ok(page),
        None => response::error("Page not found", 404),
    }
}

/// PUT /admin/pages/{uuid}
pub fn update(req: &Request, params: &[String]) -> Response {
    let uuid = &params[0];
    let existing = match db_try!(db::query_one("SELECT * FROM pages WHERE uuid = ?", p(vec![Value::from(uuid)]))) {
        Some(e) => e,
        None => return response::error("Page not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);

    let mut sets: Vec<&str> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();

    let slug_provided = req.field_str("slug").filter(|s| !s.is_empty());
    if let Some(title) = req.field_str("title").filter(|s| !s.is_empty()) {
        sets.push("title = ?");
        binds.push(Value::from(title.clone()));
        if slug_provided.is_none() {
            sets.push("slug = ?");
            binds.push(Value::from(support::slugify(&title)));
        }
    }
    if let Some(slug) = &slug_provided {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM pages WHERE slug = ? AND id <> ?",
            p(vec![Value::from(slug), Value::from(id)]),
        )) > 0
        {
            return response::validation_field("slug", "The slug has already been taken.");
        }
        sets.push("slug = ?");
        binds.push(Value::from(slug.clone()));
    }
    if let Some(body) = req.field_str("body").filter(|s| !s.is_empty()) {
        sets.push("body = ?");
        binds.push(Value::from(body));
    }
    if req.has_field("excerpt") {
        sets.push("excerpt = ?");
        binds.push(Value::from(req.field_str("excerpt")));
    }
    if req.has_field("user_id") {
        sets.push("user_id = ?");
        binds.push(Value::from(req.field_i64("user_id")));
    }
    if req.has_field("published_at") {
        sets.push("published_at = ?");
        binds.push(Value::from(req.field_str("published_at")));
    }
    if let Some(file) = req.file("featured_img") {
        if let Some(old) = existing.get("featured_img").and_then(|v| v.as_str()) {
            support::delete_upload(IMG_SUBDIR, old);
        }
        if let Ok(name) = support::store_upload(file, IMG_SUBDIR) {
            sets.push("featured_img = ?");
            binds.push(Value::from(name));
        }
    }

    sets.push("updated_at = NOW()");
    let sql = format!("UPDATE pages SET {} WHERE id = ?", sets.join(", "));
    binds.push(Value::from(id));
    db_try!(db::execute(&sql, p(binds)));

    match db_try!(find_full(uuid)) {
        Some(page) => response::success(Some(page), "Page updated successfully", 200),
        None => response::error("Page not found", 404),
    }
}

/// DELETE /admin/pages/{uuid}
pub fn destroy(_req: &Request, params: &[String]) -> Response {
    let uuid = &params[0];
    let existing = match db_try!(db::query_one("SELECT * FROM pages WHERE uuid = ?", p(vec![Value::from(uuid)]))) {
        Some(e) => e,
        None => return response::error("Page not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if let Some(img) = existing.get("featured_img").and_then(|v| v.as_str()) {
        support::delete_upload(IMG_SUBDIR, img);
    }
    db_try!(db::execute("DELETE FROM pages WHERE id = ?", p(vec![Value::from(id)])));
    response::success(None, "Page deleted successfully", 200)
}
