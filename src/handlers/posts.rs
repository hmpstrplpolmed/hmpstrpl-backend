//! Admin posts CRUD — port of `PostController`.

use mysql::Value;
use serde_json::Value as Json;

use crate::config;
use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

const IMG_SUBDIR: &str = "img/posts";

fn reading_time(body: &str) -> i64 {
    let words = body.split_whitespace().count() as i64;
    (words / 200).max(1)
}

/// Sync a post's tags: clear then re-attach the given tag ids.
fn sync_tags(post_id: i64, tags: &[Json]) -> Result<(), mysql::Error> {
    db::execute("DELETE FROM post_tag WHERE post_id = ?", p(vec![Value::from(post_id)]))?;
    for t in tags {
        if let Some(tid) = t.as_i64() {
            db::execute(
                "INSERT INTO post_tag (post_id, tag_id, created_at, updated_at) VALUES (?, ?, NOW(), NOW())",
                p(vec![Value::from(post_id), Value::from(tid)]),
            )?;
        }
    }
    Ok(())
}

/// Fetch a post by uuid with relations loaded.
fn find_full(uuid: &str) -> Result<Option<Json>, mysql::Error> {
    match db::query_one("SELECT * FROM posts WHERE uuid = ?", p(vec![Value::from(uuid)]))? {
        Some(mut post) => {
            common::enrich_post(&mut post)?;
            Ok(Some(post))
        }
        None => Ok(None),
    }
}

/// GET /admin/posts
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all("SELECT * FROM posts ORDER BY created_at DESC", p(vec![])));
    db_try!(common::enrich_posts(&mut rows));
    response::ok(Json::Array(rows))
}

/// POST /admin/posts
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
    if db_try!(db::query_scalar_i64("SELECT COUNT(*) FROM posts WHERE slug = ?", p(vec![Value::from(&slug)]))) > 0 {
        return response::validation_field("slug", "The slug has already been taken.");
    }

    let uuid = support::gen_uuid();
    let excerpt = req.field_str("excerpt");
    let category_id = req.field_i64("category_id").unwrap_or(config::default_category_id());
    let status = req.field_str("status").unwrap_or_else(|| "DRAFT".into());
    let user_id = req.field_i64("user_id").unwrap_or(config::default_user_id());
    let rt = reading_time(&body);

    let featured = req.file("featured_img").and_then(|f| support::store_upload(f, IMG_SUBDIR).ok());

    // published_at defaults to NOW() when not supplied.
    let published = req.field_str("published_at").filter(|s| !s.is_empty());
    let (pub_expr, pub_bind): (&str, Option<Value>) = match &published {
        Some(v) => ("?", Some(Value::from(v.clone()))),
        None => ("NOW()", None),
    };

    let sql = format!(
        "INSERT INTO posts (uuid, title, slug, body, excerpt, category_id, status, user_id, \
         featured_img, reading_time, views, published_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, {}, NOW(), NOW())",
        pub_expr
    );
    let mut binds = vec![
        Value::from(uuid),
        Value::from(title),
        Value::from(slug),
        Value::from(body),
        Value::from(excerpt),
        Value::from(category_id),
        Value::from(status),
        Value::from(user_id),
        Value::from(featured),
        Value::from(rt),
    ];
    if let Some(b) = pub_bind {
        binds.push(b);
    }
    let (_, id) = db_try!(db::execute(&sql, p(binds)));

    if let Some(tags) = req.field_array("tags") {
        db_try!(sync_tags(id as i64, tags));
    }

    let created = db_try!(db::query_one("SELECT * FROM posts WHERE id = ?", p(vec![Value::from(id)])));
    let mut created = created.unwrap_or(Json::Null);
    if created.is_object() {
        db_try!(common::enrich_post(&mut created));
    }
    response::success(Some(created), "Post created successfully", 201)
}

/// GET /admin/posts/{uuid}
pub fn show(_req: &Request, params: &[String]) -> Response {
    match db_try!(find_full(&params[0])) {
        Some(post) => response::ok(post),
        None => response::error("Post not found", 404),
    }
}

/// PUT /admin/posts/{uuid}
pub fn update(req: &Request, params: &[String]) -> Response {
    let uuid = &params[0];
    let existing = match db_try!(db::query_one("SELECT * FROM posts WHERE uuid = ?", p(vec![Value::from(uuid)]))) {
        Some(e) => e,
        None => return response::error("Post not found", 404),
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
            "SELECT COUNT(*) FROM posts WHERE slug = ? AND id <> ?",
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
    if req.has_field("category_id") {
        sets.push("category_id = ?");
        binds.push(Value::from(req.field_i64("category_id")));
    }
    if req.has_field("status") {
        sets.push("status = ?");
        binds.push(Value::from(req.field_str("status")));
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
    let sql = format!("UPDATE posts SET {} WHERE id = ?", sets.join(", "));
    binds.push(Value::from(id));
    db_try!(db::execute(&sql, p(binds)));

    if let Some(tags) = req.field_array("tags") {
        db_try!(sync_tags(id, tags));
    }

    match db_try!(find_full(uuid)) {
        Some(post) => response::success(Some(post), "Post updated successfully", 200),
        None => response::error("Post not found", 404),
    }
}

/// DELETE /admin/posts/{uuid}
pub fn destroy(_req: &Request, params: &[String]) -> Response {
    let uuid = &params[0];
    let existing = match db_try!(db::query_one("SELECT * FROM posts WHERE uuid = ?", p(vec![Value::from(uuid)]))) {
        Some(e) => e,
        None => return response::error("Post not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if let Some(img) = existing.get("featured_img").and_then(|v| v.as_str()) {
        support::delete_upload(IMG_SUBDIR, img);
    }
    db_try!(db::execute("DELETE FROM post_tag WHERE post_id = ?", p(vec![Value::from(id)])));
    db_try!(db::execute("DELETE FROM posts WHERE id = ?", p(vec![Value::from(id)])));
    response::success(None, "Post deleted successfully", 200)
}
