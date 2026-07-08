//! TCP listener + per-connection worker threads. Parses each request, logs it
//! verbosely, dispatches through the router, and writes the response.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Instant;

use crate::config;
use crate::server::http::{Request, Response};
use crate::server::router;
use crate::{debug, log_err, log_info};

pub async fn run() {
    let listener = match TcpListener::bind(config::bind_addr()) {
        Ok(l) => l,
        Err(e) => {
            log_err!("Failed to bind {}: {}", config::bind_addr(), e);
            return;
        }
    };
    log_info!(
        "Server listening on http://{}{}",
        config::bind_addr(),
        config::api_base()
    );

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                thread::spawn(move || handle_connection(stream));
            }
            Err(e) => log_err!("Connection error: {}", e),
        }
    }
}

fn handle_connection(mut stream: TcpStream) {
    let peer = stream
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "unknown".into());

    let started = Instant::now();
    let request = Request::parse(&stream);

    let response = match request {
        Some(req) => {
            log_request(&peer, &req);
            router::dispatch(&req)
        }
        None => {
            debug!("[{}] malformed or empty request", peer);
            Response::new(
                400,
                "application/json",
                b"{\"success\":false,\"message\":\"Bad request\"}".to_vec(),
            )
        }
    };

    let elapsed = started.elapsed().as_millis();
    log_info!(
        "[{}] -> {} ({} bytes) in {}ms",
        peer,
        response.status,
        response.body.len(),
        elapsed
    );

    if let Err(e) = stream.write_all(&response.to_bytes()) {
        log_err!("[{}] write failed: {}", peer, e);
    }
    let _ = stream.flush();
}

/// Verbose per-request log: method, path, query, headers and body fields.
fn log_request(peer: &str, req: &Request) {
    log_info!("[{}] {} {}", peer, req.method, req.path);
    if !req.query.is_empty() {
        debug!("[{}] query: {:?}", peer, req.query);
    }
    for (k, v) in &req.headers {
        // Redact the bearer token value.
        if k == "authorization" {
            debug!("[{}] header {}: <redacted>", peer, k);
        } else {
            debug!("[{}] header {}: {}", peer, k, v);
        }
    }
    for (k, v) in &req.fields {
        let shown = if k == "password" || k == "new_password" || k == "current_password" {
            "<redacted>".to_string()
        } else {
            let s = v.to_string();
            if s.len() > 200 {
                format!("{}…", &s[..200])
            } else {
                s
            }
        };
        debug!("[{}] field {}: {}", peer, k, shown);
    }
    for (k, f) in &req.files {
        debug!(
            "[{}] file {}: {} ({} bytes)",
            peer,
            k,
            f.filename,
            f.data.len()
        );
    }
}
