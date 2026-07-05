//! MySQL access layer: a shared connection pool plus small helpers that return
//! `serde_json` values, so handlers never touch raw driver types.

use mysql::prelude::*;
use mysql::{Params, Pool, Row, Value as MyValue};
use serde_json::{Map, Value as Json};
use std::sync::OnceLock;

use crate::config;

static POOL: OnceLock<Pool> = OnceLock::new();

/// Initialize the global pool. Called once at startup.
pub fn connect() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let pool = Pool::new(config::database_url())?;
    // Validate connectivity eagerly so we fail fast with a clear message.
    let mut conn = pool.get_conn()?;
    let _: Option<u8> = conn.query_first("SELECT 1")?;
    POOL.set(pool)
        .map_err(|_| "database pool already initialized")?;
    Ok(())
}

fn pool() -> &'static Pool {
    POOL.get().expect("database pool not initialized")
}

/// Convert a driver `Value` into a JSON value. Bytes are decoded as UTF-8 text
/// (all columns in this schema are textual/numeric), dates become strings.
pub fn value_to_json(v: &MyValue) -> Json {
    match v {
        MyValue::NULL => Json::Null,
        MyValue::Int(i) => Json::from(*i),
        MyValue::UInt(u) => Json::from(*u),
        MyValue::Float(f) => Json::from(*f as f64),
        MyValue::Double(f) => Json::from(*f),
        MyValue::Bytes(b) => Json::String(String::from_utf8_lossy(b).into_owned()),
        MyValue::Date(y, mo, d, h, mi, s, _us) => Json::String(format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            y, mo, d, h, mi, s
        )),
        MyValue::Time(neg, days, h, mi, s, _us) => {
            let sign = if *neg { "-" } else { "" };
            let total_h = (*days) * 24 + *h as u32;
            Json::String(format!("{}{:02}:{:02}:{:02}", sign, total_h, mi, s))
        }
    }
}

/// Map a full row into a JSON object keyed by column name.
pub fn row_to_json(row: &Row) -> Json {
    let mut map = Map::new();
    let columns = row.columns_ref();
    for (i, col) in columns.iter().enumerate() {
        let name = col.name_str().into_owned();
        let val = row.as_ref(i).cloned().unwrap_or(MyValue::NULL);
        map.insert(name, value_to_json(&val));
    }
    Json::Object(map)
}

/// Run a SELECT and return every row as a JSON object.
pub fn query_all(sql: &str, params: Params) -> Result<Vec<Json>, mysql::Error> {
    crate::debug!("SQL query_all: {}", sql);
    let mut conn = pool().get_conn()?;
    let rows: Vec<Row> = conn.exec(sql, params)?;
    Ok(rows.iter().map(row_to_json).collect())
}

/// Run a SELECT expected to return at most one row.
pub fn query_one(sql: &str, params: Params) -> Result<Option<Json>, mysql::Error> {
    crate::debug!("SQL query_one: {}", sql);
    let mut conn = pool().get_conn()?;
    let row: Option<Row> = conn.exec_first(sql, params)?;
    Ok(row.as_ref().map(row_to_json))
}

/// Fetch a single scalar `i64` (e.g. COUNT queries). Returns 0 when NULL/absent.
pub fn query_scalar_i64(sql: &str, params: Params) -> Result<i64, mysql::Error> {
    crate::debug!("SQL scalar: {}", sql);
    let mut conn = pool().get_conn()?;
    let v: Option<i64> = conn.exec_first(sql, params)?;
    Ok(v.unwrap_or(0))
}

/// Execute an INSERT/UPDATE/DELETE, returning `(rows_affected, last_insert_id)`.
pub fn execute(sql: &str, params: Params) -> Result<(u64, u64), mysql::Error> {
    crate::debug!("SQL execute: {}", sql);
    let mut conn = pool().get_conn()?;
    conn.exec_drop(sql, params)?;
    Ok((conn.affected_rows(), conn.last_insert_id()))
}
