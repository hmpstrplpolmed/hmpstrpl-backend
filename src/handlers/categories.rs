//! Admin post-category CRUD — port of `CategoryController`.
//!
//! NOTE: the live `posts_categories` table has no `description` column, so the
//! field is accepted but not persisted (matches what the DB can actually store).

use mysql::Value;
use serde_json::Value as Json;

use crate::database::mysql as db;
use crate::db_try;
use crate::handlers::common::{self, p};
use crate::server::http::{Request, Response};
use crate::server::response;
use crate::support;

fn posts_count(id: i64) -> Result<i64, mysql::Error> {
    db::query_scalar_i64(
        "SELECT COUNT(*) FROM posts WHERE category_id = ?",
        p(vec![Value::from(id)]),
    )
}

/// GET /admin/categories
pub fn index(_req: &Request, _p: &[String]) -> Response {
    let mut rows = db_try!(db::query_all(
        "SELECT * FROM posts_categories ORDER BY created_at DESC",
        p(vec![])
    ));
    for row in rows.iter_mut() {
        if let Some(id) = common::obj_i64(row, "id") {
            let c = db_try!(posts_count(id));
            common::insert_count(row, "posts_count", c);
        }
    }
    response::ok(Json::Array(rows))
}

/// POST /admin/categories
pub fn store(req: &Request, _p: &[String]) -> Response {
    let name = req.field_str("name").unwrap_or_default();
    if name.is_empty() {
        return response::validation_field("name", "The name field is required.");
    }
    if db_try!(db::query_scalar_i64(
        "SELECT COUNT(*) FROM posts_categories WHERE name = ?",
        p(vec![Value::from(&name)])
    )) > 0
    {
        return response::validation_field("name", "The name has already been taken.");
    }
    let slug = support::slugify(&name);
    let (_, id) = db_try!(db::execute(
        "INSERT INTO posts_categories (name, slug, created_at, updated_at) VALUES (?, ?, NOW(), NOW())",
        p(vec![Value::from(name), Value::from(slug)]),
    ));
    let row = db_try!(db::query_one(
        "SELECT * FROM posts_categories WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Category created successfully", 201)
}

/// GET /admin/categories/{id}
pub fn show(_req: &Request, params: &[String]) -> Response {
    let mut row = match db_try!(db::query_one(
        "SELECT * FROM posts_categories WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Category not found", 404),
    };
    if let Some(id) = common::obj_i64(&row, "id") {
        let c = db_try!(posts_count(id));
        common::insert_count(&mut row, "posts_count", c);
    }
    response::ok(row)
}

/// PUT /admin/categories/{id}
pub fn update(req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT * FROM posts_categories WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Category not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);

    if let Some(name) = req.field_str("name").filter(|s| !s.is_empty()) {
        if db_try!(db::query_scalar_i64(
            "SELECT COUNT(*) FROM posts_categories WHERE name = ? AND id <> ?",
            p(vec![Value::from(&name), Value::from(id)]),
        )) > 0
        {
            return response::validation_field("name", "The name has already been taken.");
        }
        let slug = support::slugify(&name);
        db_try!(db::execute(
            "UPDATE posts_categories SET name = ?, slug = ?, updated_at = NOW() WHERE id = ?",
            p(vec![Value::from(name), Value::from(slug), Value::from(id)]),
        ));
    }

    let row = db_try!(db::query_one(
        "SELECT * FROM posts_categories WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(row, "Category updated successfully", 200)
}

/// DELETE /admin/categories/{id}
pub fn destroy(_req: &Request, params: &[String]) -> Response {
    let existing = match db_try!(db::query_one(
        "SELECT id FROM posts_categories WHERE id = ?",
        p(vec![Value::from(&params[0])])
    )) {
        Some(r) => r,
        None => return response::error("Category not found", 404),
    };
    let id = common::obj_i64(&existing, "id").unwrap_or(0);
    if db_try!(posts_count(id)) > 0 {
        return response::error("Cannot delete category with existing posts", 409);
    }
    db_try!(db::execute(
        "DELETE FROM posts_categories WHERE id = ?",
        p(vec![Value::from(id)])
    ));
    response::success(None, "Category deleted successfully", 200)
}
