//! Public (non-authenticated) endpoints — the Rust port of `WebController`.

use mysql::Value;
use serde_json::{Value as Json, json};

use crate::config;
use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

/// Increment the `views` column of a table row and return the new count.
fn bump_views(table: &str, id: i64) {
    let sql = format!("UPDATE {} SET views = views + 1 WHERE id = ?", table);
    if let Err(e) = db::execute(&sql, p(vec![Value::from(id)])) {
        crate::log_warn!("failed to bump views on {}: {}", table, e);
    }
}

/// GET /  — latest published posts for categories 1 and 2 (max 3 each).
pub fn home(_req: &Request, _p: &[String]) -> Response {
    let fetch = |cat: i64| -> Result<Vec<Json>, mysql::Error> {
        let mut posts = db::query_all(
            "SELECT * FROM posts WHERE category_id = ? AND status = 'PUBLISHED' \
             ORDER BY published_at DESC LIMIT 3",
            p(vec![Value::from(cat)]),
        )?;
        common::enrich_posts(&mut posts)?;
        Ok(posts)
    };

    let cat1 = db_try!(db::query_one(
        "SELECT * FROM posts_categories WHERE id = 1",
        p(vec![])
    ));
    let cat2 = db_try!(db::query_one(
        "SELECT * FROM posts_categories WHERE id = 2",
        p(vec![])
    ));
    let posts1 = if cat1.is_some() {
        db_try!(fetch(1))
    } else {
        vec![]
    };
    let posts2 = if cat2.is_some() {
        db_try!(fetch(2))
    } else {
        vec![]
    };

    response::ok(json!({
        "category_1": { "category": cat1.unwrap_or(Json::Null), "posts": posts1 },
        "category_2": { "category": cat2.unwrap_or(Json::Null), "posts": posts2 },
    }))
}

/// GET /posts — paginated published posts.
pub fn posts(req: &Request, _p: &[String]) -> Response {
    let page = support::page_param(req.query("page"));
    let per = config::per_page();
    let total = db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM posts WHERE status = 'PUBLISHED'",
        p(vec![])
    ));
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM posts WHERE status = 'PUBLISHED' ORDER BY published_at DESC LIMIT ? OFFSET ?",
        p(vec![Value::from(per), Value::from((page - 1) * per)]),
    ));
    db_try!(common::enrich_posts(&mut rows));
    let path = format!("{}/posts", config::api_base());
    response::ok(support::paginator(rows, total, page, per, &path))
}

/// GET /posts/{slug} — single published post; increments views.
pub fn post(_req: &Request, params: &[String]) -> Response {
    let slug = &params[0];
    let mut row = match db_try!(db::query_one(
        "SELECT * FROM posts WHERE slug = ? AND status = 'PUBLISHED'",
        p(vec![Value::from(slug)]),
    )) {
        Some(r) => r,
        None => return response::error("Post not found", 404),
    };
    if let Some(id) = common::obj_i64(&row, "id") {
        bump_views("posts", id);
        if let Some(v) = row.get("views").and_then(|x| x.as_i64()) {
            row["views"] = json!(v + 1);
        }
    }
    db_try!(common::enrich_post(&mut row));
    response::ok(row)
}

/// GET /pages — published pages.
pub fn pages(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM pages WHERE published_at IS NOT NULL AND deleted_at IS NULL \
         ORDER BY published_at DESC",
        p(vec![]),
    ));
    db_try!(common::enrich_pages(&mut rows));
    response::ok(Json::Array(rows))
}

/// GET /pages/{slug} — single published page; increments views.
pub fn page(_req: &Request, params: &[String]) -> Response {
    let slug = &params[0];
    let mut row = match db_try!(db::query_one(
        "SELECT * FROM pages WHERE slug = ? AND published_at IS NOT NULL AND deleted_at IS NULL",
        p(vec![Value::from(slug)]),
    )) {
        Some(r) => r,
        None => return response::error("Page not found", 404),
    };
    if let Some(id) = common::obj_i64(&row, "id") {
        bump_views("pages", id);
        if let Some(v) = row.get("views").and_then(|x| x.as_i64()) {
            row["views"] = json!(v + 1);
        }
    }
    db_try!(common::enrich_page(&mut row));
    response::ok(row)
}

/// GET /categories — all categories.
pub fn categories(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all("SELECT * FROM posts_categories", p(vec![])));
    response::ok(Json::Array(rows))
}

/// GET /tags — all tags with `posts_count`.
pub fn tags(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all("SELECT * FROM tags", p(vec![])));
    for tag in rows.iter_mut() {
        if let Some(id) = common::obj_i64(tag, "id") {
            let c = db_try!(db::query_scalar_i64(
                "SELECT COUNT(*) FROM post_tag WHERE tag_id = ?",
                p(vec![Value::from(id)])
            ));
            common::insert_count(tag, "posts_count", c);
        }
    }
    response::ok(Json::Array(rows))
}

/// GET /management-years
pub fn management_years(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all(
        "SELECT * FROM hmpstrpl_managementyears",
        p(vec![])
    ));
    response::ok(Json::Array(rows))
}

/// GET /divisions
pub fn divisions(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all("SELECT * FROM hmpstrpl_divisions", p(vec![])));
    response::ok(Json::Array(rows))
}

/// GET /positions
pub fn positions(_req: &Request, _p: &[String]) -> Response {
    let rows = db_try!(db::query_all("SELECT * FROM hmpstrpl_positions", p(vec![])));
    response::ok(Json::Array(rows))
}

/// GET /members — all members with relations.
pub fn members(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all("SELECT * FROM hmpstrpl_members", p(vec![])));
    db_try!(common::enrich_members(&mut rows));
    response::ok(Json::Array(rows))
}

/// GET /struktur-organisasi/{year?}/{division?}
///
/// Response shape depends on the params (to match the frontend):
/// - no params      → flat array of all members (with relations)
/// - `{year}`        → the `ManagementYear` object with nested
///                     `divisions[].members[]` (each member enriched)
/// - `{year}/{div}`  → flat `Member[]` for that division in that year
pub fn struktur(_req: &Request, params: &[String]) -> Response {
    let year_slug = params.first().map(|s| s.as_str()).unwrap_or("");
    let div_slug = params.get(1).map(|s| s.as_str()).unwrap_or("");

    // No period → every member (legacy behaviour).
    if year_slug.is_empty() {
        let mut rows = db_try!(db::query_all("SELECT * FROM hmpstrpl_members", p(vec![])));
        db_try!(common::enrich_members(&mut rows));
        return response::ok(Json::Array(rows));
    }

    // Resolve the management year.
    let mut year = match db_try!(db::query_one(
        "SELECT * FROM hmpstrpl_managementyears WHERE slug = ?",
        p(vec![Value::from(year_slug)]),
    )) {
        Some(y) => y,
        None => return response::error("Management year not found", 404),
    };
    let year_id = common::obj_i64(&year, "id").unwrap_or(0);

    // Period + division → flat members for that division (matched by slug or alias).
    if !div_slug.is_empty() {
        let div = db_try!(db::query_one(
            "SELECT id FROM hmpstrpl_divisions WHERE slug = ? OR alias = ?",
            p(vec![Value::from(div_slug), Value::from(div_slug)]),
        ));
        let div_id = match div.and_then(|d| common::obj_i64(&d, "id")) {
            Some(id) => id,
            None => return response::error("Division not found", 404),
        };
        let mut rows = db_try!(db::query_all(
            "SELECT * FROM hmpstrpl_members WHERE managementyear_id = ? AND division_id = ?",
            p(vec![Value::from(year_id), Value::from(div_id)]),
        ));
        db_try!(common::enrich_members(&mut rows));
        return response::ok(Json::Array(rows));
    }

    // Period only → nested ManagementYear with divisions that have members.
    let divisions = db_try!(db::query_all(
        "SELECT DISTINCT d.* FROM hmpstrpl_divisions d \
         JOIN hmpstrpl_members m ON m.division_id = d.id \
         WHERE m.managementyear_id = ? ORDER BY d.id",
        p(vec![Value::from(year_id)]),
    ));

    let mut nested_divisions = Vec::with_capacity(divisions.len());
    for mut division in divisions {
        let div_id = common::obj_i64(&division, "id").unwrap_or(0);
        let mut members = db_try!(db::query_all(
            "SELECT * FROM hmpstrpl_members WHERE managementyear_id = ? AND division_id = ?",
            p(vec![Value::from(year_id), Value::from(div_id)]),
        ));
        db_try!(common::enrich_members(&mut members));
        if let Some(obj) = division.as_object_mut() {
            obj.insert("members".into(), Json::Array(members));
        }
        nested_divisions.push(division);
    }

    if let Some(obj) = year.as_object_mut() {
        obj.insert("divisions".into(), Json::Array(nested_divisions));
    }
    response::ok(year)
}

/// GET /author/{username} — author info + their published posts (paginated).
pub fn author(req: &Request, params: &[String]) -> Response {
    let username = &params[0];
    let user = match db_try!(db::query_one(
        "SELECT id, name, email, username, userimg, bio, email_verified_at, created_at, updated_at \
         FROM users WHERE username = ?",
        p(vec![Value::from(username)]),
    )) {
        Some(u) => u,
        None => return response::error("Author not found", 404),
    };
    let uid = common::obj_i64(&user, "id").unwrap_or(0);
    let page = support::page_param(req.query("page"));
    let per = config::per_page();
    let total = db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM posts WHERE user_id = ? AND status = 'PUBLISHED'",
        p(vec![Value::from(uid)]),
    ));
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM posts WHERE user_id = ? AND status = 'PUBLISHED' \
         ORDER BY published_at DESC LIMIT ? OFFSET ?",
        p(vec![
            Value::from(uid),
            Value::from(per),
            Value::from((page - 1) * per)
        ]),
    ));
    db_try!(common::enrich_posts(&mut rows));
    let path = format!("{}/author/{}", config::api_base(), username);
    response::ok(json!({
        "author": user,
        "posts": support::paginator(rows, total, page, per, &path),
    }))
}

/// GET /search?q= — search published posts by title/body (paginated).
pub fn search(req: &Request, _p: &[String]) -> Response {
    let q = match req.query("q") {
        Some(q) if !q.is_empty() => q.to_string(),
        _ => return response::error("Query parameter q is required", 400),
    };
    let like = format!("%{}%", q);
    let page = support::page_param(req.query("page"));
    let per = config::per_page();
    let total = db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM posts WHERE status = 'PUBLISHED' AND (title LIKE ? OR body LIKE ?)",
        p(vec![Value::from(&like), Value::from(&like)]),
    ));
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM posts WHERE status = 'PUBLISHED' AND (title LIKE ? OR body LIKE ?) \
         ORDER BY published_at DESC LIMIT ? OFFSET ?",
        p(vec![
            Value::from(&like),
            Value::from(&like),
            Value::from(per),
            Value::from((page - 1) * per),
        ]),
    ));
    db_try!(common::enrich_posts(&mut rows));
    let path = format!("{}/search", config::api_base());
    response::ok(support::paginator(rows, total, page, per, &path))
}
