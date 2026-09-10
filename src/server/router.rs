//! Request router. Strips the `/api/v1` prefix, enforces the admin header
//! middleware for protected routes, and dispatches to handlers. Path patterns
//! support `{param}` and trailing optional `{param?}` segments.

use crate::config;
use crate::handlers;
use crate::server::http::{Request, Response};
use crate::server::response;

/// Match a route `pattern` against `path`, returning captured params in order.
/// Trailing `{name?}` segments are optional (captured as empty string).
fn route(pattern: &str, path: &str) -> Option<Vec<String>> {
    let p: Vec<&str> = pattern
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let s: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();

    let mut params = Vec::new();
    let mut si = 0usize;
    for seg in &p {
        let is_param = seg.starts_with('{') && seg.ends_with('}');
        let optional = seg.ends_with("?}");
        if is_param {
            if si < s.len() {
                params.push(s[si].to_string());
                si += 1;
            } else if optional {
                params.push(String::new());
            } else {
                return None;
            }
        } else {
            if si < s.len() && s[si] == *seg {
                si += 1;
            } else {
                return None;
            }
        }
    }
    if si != s.len() {
        return None;
    }
    Some(params)
}

/// Validate the `X-User-Author` / `X-Kampus-User` admin headers.
fn check_headers(req: &Request) -> Option<Response> {
    let author = req.header(config::HEADER_USER_AUTHOR);
    let kampus = req.header(config::HEADER_KAMPUS_USER);
    match (author, kampus) {
        (None, _) | (_, None) => Some(response::error(
            "Missing required headers: X-User-Author and X-Kampus-User",
            401,
        )),
        (Some(a), _) if a != config::expect_user_author() => {
            Some(response::error("Invalid X-User-Author header value", 401))
        }
        (_, Some(k)) if k != config::expect_kampus_user() => {
            Some(response::error("Invalid X-Kampus-User header value", 401))
        }
        _ => None,
    }
}

/// Validate the Bearer token (JWT/Sanctum) against personal_access_tokens table.
fn check_bearer(req: &Request) -> Option<Response> {
    let auth = match req.header("authorization") {
        Some(a) if !a.is_empty() => a,
        _ => return Some(response::error("Unauthorized: Missing Authorization header", 401)),
    };
    let (id, plain) = match crate::support::parse_bearer(auth) {
        Some(pair) => pair,
        None => return Some(response::error("Unauthorized: Invalid Bearer token format", 401)),
    };
    let hashed = crate::support::token_hash(&plain);
    let valid = crate::database::mysql::query_scalar_i64(
        "SELECT COUNT(*) FROM personal_access_tokens WHERE id = ? AND token = ?",
        crate::handlers::common::p(vec![mysql::Value::from(id), mysql::Value::from(hashed)]),
    )
    .unwrap_or(0);
    if valid > 0 {
        None
    } else {
        Some(response::error("Unauthorized: Invalid or expired token", 401))
    }
}

/// Entry point: turn a parsed request into a response.
pub fn dispatch(req: &Request) -> Response {
    // CORS preflight.
    if req.method == "OPTIONS" {
        return Response::new(204, "text/plain", Vec::new());
    }

    // Uploaded assets are served from the server root at /storage/... (Laravel
    // public-disk convention), outside the /api/v1 prefix.
    if let Some(rel) = req.path.strip_prefix("/storage/") {
        if req.method == "GET" || req.method == "HEAD" {
            return crate::server::static_files::serve(rel);
        }
    }

    // Discord interactions endpoint (root level, no /api/v1 prefix).
    if req.path == "/interactions" && req.method == "POST" {
        return crate::handlers::discord_interactions::handle(req);
    }

    // Everything else lives under /api/v1.
    let full = req.path.as_str();
    let path = match full.strip_prefix(config::api_base()) {
        Some(rest) if rest.is_empty() => "/",
        Some(rest) => rest,
        None => return response::error("Not found", 404),
    };
    let m = req.method.as_str();

    let protected = path.starts_with("/admin") || path == "/auth/logout";
    if protected {
        if let Some(err) = check_headers(req) {
            return err;
        }
    }

    // Extra dual-layer protection: sensitive Instagram admin endpoints also require valid Bearer token
    if path.starts_with("/admin/instagram") {
        if let Some(err) = check_bearer(req) {
            return err;
        }
    }

    // Helper macro: try a route; on match, call handler and return.
    macro_rules! try_route {
        ($method:expr, $pat:expr, $handler:expr) => {
            if m == $method {
                if let Some(p) = route($pat, path) {
                    return $handler(req, &p);
                }
            }
        };
    }

    // Graduation check (public)
    try_route!("GET", "/graduations/check", handlers::graduations::check);

    // ---------------- PUBLIC ----------------
    try_route!("GET", "/", handlers::web::home);
    try_route!("GET", "/posts", handlers::web::posts);
    try_route!("GET", "/posts/{slug}", handlers::web::post);
    try_route!("GET", "/pages", handlers::web::pages);
    try_route!("GET", "/pages/{slug}", handlers::web::page);
    try_route!("GET", "/categories", handlers::web::categories);
    try_route!("GET", "/tags", handlers::web::tags);
    try_route!("GET", "/management-years", handlers::web::management_years);
    try_route!("GET", "/divisions", handlers::web::divisions);
    try_route!("GET", "/positions", handlers::web::positions);
    try_route!("GET", "/members", handlers::web::members);
    try_route!(
        "GET",
        "/struktur-organisasi/{year?}/{division?}",
        handlers::web::struktur
    );
    try_route!("GET", "/author/{username}", handlers::web::author);
    try_route!("GET", "/search", handlers::web::search);
    try_route!("POST", "/contact", handlers::misc::contact_store);
    try_route!("POST", "/auth/login", handlers::auth::login);
    try_route!("POST", "/auth/register", handlers::auth::register);

    // Instagram (public feed)
    try_route!("GET", "/instagram/feed", handlers::instagram::feed);
    try_route!("GET", "/instagram/feed/{id}", handlers::instagram::show);

    // ---------------- PROTECTED ----------------
    try_route!("POST", "/auth/logout", handlers::auth::logout);

    // Dashboard
    try_route!("GET", "/admin/stats", handlers::misc::stats);

    // Posts
    try_route!("GET", "/admin/posts", handlers::posts::index);
    try_route!("POST", "/admin/posts", handlers::posts::store);
    try_route!("GET", "/admin/posts/{uuid}", handlers::posts::show);
    try_route!("PUT", "/admin/posts/{uuid}", handlers::posts::update);
    try_route!("DELETE", "/admin/posts/{uuid}", handlers::posts::destroy);

    // Pages
    try_route!("GET", "/admin/pages", handlers::pages::index);
    try_route!("POST", "/admin/pages", handlers::pages::store);
    try_route!("GET", "/admin/pages/{uuid}", handlers::pages::show);
    try_route!("PUT", "/admin/pages/{uuid}", handlers::pages::update);
    try_route!("DELETE", "/admin/pages/{uuid}", handlers::pages::destroy);

    // Categories
    try_route!("GET", "/admin/categories", handlers::categories::index);
    try_route!("POST", "/admin/categories", handlers::categories::store);
    try_route!("GET", "/admin/categories/{id}", handlers::categories::show);
    try_route!(
        "PUT",
        "/admin/categories/{id}",
        handlers::categories::update
    );
    try_route!(
        "DELETE",
        "/admin/categories/{id}",
        handlers::categories::destroy
    );

    // Tags
    try_route!("GET", "/admin/tags", handlers::tags::index);
    try_route!("POST", "/admin/tags", handlers::tags::store);
    try_route!("GET", "/admin/tags/{slug}", handlers::tags::show);
    try_route!("PUT", "/admin/tags/{slug}", handlers::tags::update);
    try_route!("DELETE", "/admin/tags/{slug}", handlers::tags::destroy);

    // Media
    try_route!("GET", "/admin/media", handlers::media::index);
    try_route!("POST", "/admin/media", handlers::media::store);
    try_route!("DELETE", "/admin/media/{id}", handlers::media::destroy);

    // Members
    try_route!("GET", "/admin/members", handlers::members::index);
    try_route!("POST", "/admin/members", handlers::members::store);
    try_route!("GET", "/admin/members/{uuid}", handlers::members::show);
    try_route!("PUT", "/admin/members/{uuid}", handlers::members::update);
    try_route!(
        "DELETE",
        "/admin/members/{uuid}",
        handlers::members::destroy
    );

    // Divisions
    try_route!(
        "GET",
        "/admin/divisions",
        handlers::orgunits::divisions_index
    );
    try_route!(
        "POST",
        "/admin/divisions",
        handlers::orgunits::divisions_store
    );
    try_route!(
        "GET",
        "/admin/divisions/{id}",
        handlers::orgunits::divisions_show
    );
    try_route!(
        "PUT",
        "/admin/divisions/{id}",
        handlers::orgunits::divisions_update
    );
    try_route!(
        "DELETE",
        "/admin/divisions/{id}",
        handlers::orgunits::divisions_destroy
    );

    // Management years
    try_route!(
        "GET",
        "/admin/management-years",
        handlers::orgunits::years_index
    );
    try_route!(
        "POST",
        "/admin/management-years",
        handlers::orgunits::years_store
    );
    try_route!(
        "GET",
        "/admin/management-years/{id}",
        handlers::orgunits::years_show
    );
    try_route!(
        "PUT",
        "/admin/management-years/{id}",
        handlers::orgunits::years_update
    );
    try_route!(
        "DELETE",
        "/admin/management-years/{id}",
        handlers::orgunits::years_destroy
    );

    // Positions
    try_route!(
        "GET",
        "/admin/positions",
        handlers::orgunits::positions_index
    );
    try_route!(
        "POST",
        "/admin/positions",
        handlers::orgunits::positions_store
    );
    try_route!(
        "GET",
        "/admin/positions/{id}",
        handlers::orgunits::positions_show
    );
    try_route!(
        "PUT",
        "/admin/positions/{id}",
        handlers::orgunits::positions_update
    );
    try_route!(
        "DELETE",
        "/admin/positions/{id}",
        handlers::orgunits::positions_destroy
    );

    // Users
    try_route!("GET", "/admin/users", handlers::users::index);
    try_route!("POST", "/admin/users", handlers::users::store);
    // NOTE: /admin/users/{id}/roles is more specific — test it before {id}.
    try_route!(
        "PUT",
        "/admin/users/{id}/roles",
        handlers::authorization::assign_roles
    );
    try_route!("GET", "/admin/users/{id}", handlers::users::show);
    try_route!("PUT", "/admin/users/{id}", handlers::users::update);
    try_route!("DELETE", "/admin/users/{id}", handlers::users::destroy);

    // Contacts
    try_route!("GET", "/admin/contacts", handlers::misc::contacts_index);
    try_route!("GET", "/admin/contacts/{id}", handlers::misc::contacts_show);
    try_route!(
        "DELETE",
        "/admin/contacts/{id}",
        handlers::misc::contacts_destroy
    );

    // Graduations
    try_route!("GET", "/admin/graduations", handlers::graduations::index);
    try_route!("POST", "/admin/graduations", handlers::graduations::store);
    try_route!(
        "GET",
        "/admin/graduations/{id}",
        handlers::graduations::show
    );
    try_route!(
        "PUT",
        "/admin/graduations/{id}",
        handlers::graduations::update
    );
    try_route!(
        "DELETE",
        "/admin/graduations/{id}",
        handlers::graduations::destroy
    );

    // Forms
    try_route!("GET", "/admin/forms", handlers::misc::forms_index);
    try_route!("GET", "/admin/forms/{id}", handlers::misc::forms_show);
    try_route!("DELETE", "/admin/forms/{id}", handlers::misc::forms_destroy);

    // Settings
    try_route!("GET", "/admin/settings", handlers::misc::settings_index);
    try_route!("POST", "/admin/settings", handlers::misc::settings_store);
    try_route!("GET", "/admin/settings/{id}", handlers::misc::settings_show);
    try_route!(
        "PUT",
        "/admin/settings/{id}",
        handlers::misc::settings_update
    );
    try_route!(
        "DELETE",
        "/admin/settings/{id}",
        handlers::misc::settings_destroy
    );

    // Profile
    try_route!("GET", "/admin/profile/{id}", handlers::misc::profile_show);
    try_route!(
        "PUT",
        "/admin/profile/{id}/password",
        handlers::misc::profile_password
    );
    try_route!("PUT", "/admin/profile/{id}", handlers::misc::profile_update);

    // Authorization
    try_route!(
        "GET",
        "/admin/authorization",
        handlers::authorization::index
    );
    try_route!(
        "GET",
        "/admin/authorization/roles",
        handlers::authorization::roles
    );
    try_route!(
        "GET",
        "/admin/authorization/permissions",
        handlers::authorization::permissions
    );
    try_route!(
        "POST",
        "/admin/authorization/permissions",
        handlers::authorization::store_permission
    );
    try_route!(
        "DELETE",
        "/admin/authorization/permissions",
        handlers::authorization::destroy_permission
    );

    // Instagram Integration (Admin management)
    try_route!("GET", "/admin/instagram/auth-url", handlers::instagram::auth_url);
    try_route!("POST", "/admin/instagram/exchange", handlers::instagram::exchange);
    try_route!("GET", "/admin/instagram/status", handlers::instagram::status);
    try_route!("POST", "/admin/instagram/refresh", handlers::instagram::refresh);

    response::error("Not found", 404)
}
