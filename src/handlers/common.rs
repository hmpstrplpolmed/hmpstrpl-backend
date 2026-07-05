//! Shared handler helpers: parameter building, relation enrichment (the Rust
//! equivalent of Eloquent's `with()`), and small query utilities.

use mysql::{Params, Value};
use serde_json::{json, Value as Json};

use crate::database::mysql as db;

/// Build positional query params from a vector of driver values.
pub fn p(vals: Vec<Value>) -> Params {
    if vals.is_empty() {
        Params::Empty
    } else {
        Params::Positional(vals)
    }
}

/// Map any DB error into a logged 500 and early-return from a handler.
#[macro_export]
macro_rules! db_try {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => {
                $crate::log_err!("DB error: {}", e);
                return $crate::server::response::error("Server error", 500);
            }
        }
    };
}

/// Read an integer field out of a JSON object (columns come back as numbers).
pub fn obj_i64(v: &Json, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

/// Public projection of a user (password / remember_token hidden).
pub fn user_public(id: i64) -> Result<Json, mysql::Error> {
    let row = db::query_one(
        "SELECT id, name, email, username, userimg, bio, email_verified_at, created_at, updated_at \
         FROM users WHERE id = ?",
        p(vec![Value::from(id)]),
    )?;
    Ok(row.unwrap_or(Json::Null))
}

fn category(id: i64) -> Result<Json, mysql::Error> {
    let row = db::query_one(
        "SELECT * FROM posts_categories WHERE id = ?",
        p(vec![Value::from(id)]),
    )?;
    Ok(row.unwrap_or(Json::Null))
}

fn tags_for_post(post_id: i64) -> Result<Json, mysql::Error> {
    let rows = db::query_all(
        "SELECT t.* FROM tags t JOIN post_tag pt ON pt.tag_id = t.id WHERE pt.post_id = ?",
        p(vec![Value::from(post_id)]),
    )?;
    Ok(Json::Array(rows))
}

/// Attach `user`, `category`, `tag` relations onto a single post object.
pub fn enrich_post(post: &mut Json) -> Result<(), mysql::Error> {
    let uid = obj_i64(post, "user_id");
    let cid = obj_i64(post, "category_id");
    let pid = obj_i64(post, "id");
    if let Some(obj) = post.as_object_mut() {
        obj.insert("user".into(), match uid {
            Some(id) => user_public(id)?,
            None => Json::Null,
        });
        obj.insert("category".into(), match cid {
            Some(id) => category(id)?,
            None => Json::Null,
        });
        obj.insert("tag".into(), match pid {
            Some(id) => tags_for_post(id)?,
            None => Json::Array(vec![]),
        });
    }
    Ok(())
}

pub fn enrich_posts(posts: &mut [Json]) -> Result<(), mysql::Error> {
    for post in posts.iter_mut() {
        enrich_post(post)?;
    }
    Ok(())
}

/// Attach `user` relation onto a page object.
pub fn enrich_page(page: &mut Json) -> Result<(), mysql::Error> {
    let uid = obj_i64(page, "user_id");
    if let Some(obj) = page.as_object_mut() {
        obj.insert("user".into(), match uid {
            Some(id) => user_public(id)?,
            None => Json::Null,
        });
    }
    Ok(())
}

pub fn enrich_pages(pages: &mut [Json]) -> Result<(), mysql::Error> {
    for page in pages.iter_mut() {
        enrich_page(page)?;
    }
    Ok(())
}

/// Attach `division`, `position`, `managementyear` relations onto a member.
pub fn enrich_member(member: &mut Json) -> Result<(), mysql::Error> {
    let did = obj_i64(member, "division_id");
    let posid = obj_i64(member, "position_id");
    let yid = obj_i64(member, "managementyear_id");
    let division = match did {
        Some(id) => db::query_one("SELECT * FROM hmpstrpl_divisions WHERE id = ?", p(vec![Value::from(id)]))?.unwrap_or(Json::Null),
        None => Json::Null,
    };
    let position = match posid {
        Some(id) => db::query_one("SELECT * FROM hmpstrpl_positions WHERE id = ?", p(vec![Value::from(id)]))?.unwrap_or(Json::Null),
        None => Json::Null,
    };
    let year = match yid {
        Some(id) => db::query_one("SELECT * FROM hmpstrpl_managementyears WHERE id = ?", p(vec![Value::from(id)]))?.unwrap_or(Json::Null),
        None => Json::Null,
    };
    if let Some(obj) = member.as_object_mut() {
        obj.insert("division".into(), division);
        obj.insert("position".into(), position);
        obj.insert("managementyear".into(), year);
    }
    Ok(())
}

pub fn enrich_members(members: &mut [Json]) -> Result<(), mysql::Error> {
    for m in members.iter_mut() {
        enrich_member(m)?;
    }
    Ok(())
}

/// Insert a `key: count` integer onto a JSON object.
pub fn insert_count(obj: &mut Json, key: &str, count: i64) {
    if let Some(map) = obj.as_object_mut() {
        map.insert(key.into(), json!(count));
    }
}
