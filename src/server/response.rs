//! JSON response helpers mirroring the Laravel `ApiController` envelope:
//! `{ "success": bool, "message": string, "data"?: ..., "errors"?: ... }`.

use serde_json::{Value as Json, json};

use super::http::Response;

fn json_response(status: u16, value: Json) -> Response {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    Response::new(status, "application/json", body)
}

/// Success envelope. `data` is omitted entirely when `None` (matches PHP).
pub fn success(data: Option<Json>, message: &str, code: u16) -> Response {
    let mut obj = json!({ "success": true, "message": message });
    if let Some(d) = data {
        obj["data"] = d;
    }
    json_response(code, obj)
}

/// `200 OK` success with data.
pub fn ok(data: Json) -> Response {
    success(Some(data), "Success", 200)
}

/// Error envelope without a field-level breakdown.
pub fn error(message: &str, code: u16) -> Response {
    json_response(code, json!({ "success": false, "message": message }))
}

/// Error envelope carrying a `422` validation `errors` object (Laravel style).
pub fn validation_error(errors: Json) -> Response {
    json_response(
        422,
        json!({
            "success": false,
            "message": "The given data was invalid.",
            "errors": errors,
        }),
    )
}

/// Convenience: single-field validation error.
pub fn validation_field(field: &str, message: &str) -> Response {
    validation_error(json!({ field: [message] }))
}
