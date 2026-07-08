//! Minimal HTTP/1.1 request parsing and response building.
//!
//! Supports JSON, `application/x-www-form-urlencoded` and `multipart/form-data`
//! request bodies. Body fields are normalized into a single JSON-keyed map so
//! handlers read them uniformly regardless of the incoming content type.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;

use serde_json::Value as Json;

/// An uploaded file extracted from a multipart body.
pub struct UploadedFile {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// A parsed HTTP request.
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub fields: HashMap<String, Json>,
    pub files: HashMap<String, UploadedFile>,
    pub raw_body: Vec<u8>,
}

impl Request {
    /// Read and parse a request from the stream. Returns `None` on malformed or
    /// empty input (client closed connection).
    pub fn parse(stream: &TcpStream) -> Option<Request> {
        let mut reader = BufReader::new(stream);

        // ----- request line -----
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut parts = line.trim_end().split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();

        // ----- headers -----
        let mut headers: HashMap<String, String> = HashMap::new();
        loop {
            let mut hl = String::new();
            if reader.read_line(&mut hl).ok()? == 0 {
                break;
            }
            let trimmed = hl.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        // ----- split path & query -----
        let (raw_path, raw_query) = match target.split_once('?') {
            Some((p, q)) => (p.to_string(), q.to_string()),
            None => (target.clone(), String::new()),
        };
        let path = url_decode(&raw_path);
        let query = parse_query(&raw_query);

        // ----- body -----
        let content_length: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).ok()?;
        }

        // Keep the raw header (the multipart boundary is case-sensitive and must
        // not be lowercased); use a lowercased copy only for type matching.
        let content_type_raw = headers.get("content-type").cloned().unwrap_or_default();
        let content_type = content_type_raw.to_ascii_lowercase();

        let raw_body = body.clone();

        let mut fields: HashMap<String, Json> = HashMap::new();
        let mut files: HashMap<String, UploadedFile> = HashMap::new();

        if content_type.contains("application/json") {
            if let Ok(Json::Object(map)) = serde_json::from_slice::<Json>(&body) {
                for (k, v) in map {
                    fields.insert(k, v);
                }
            }
        } else if content_type.contains("application/x-www-form-urlencoded") {
            let text = String::from_utf8_lossy(&body);
            for (k, v) in parse_query(&text) {
                fields.insert(k, Json::String(v));
            }
        } else if content_type.contains("multipart/form-data") {
            if let Some(boundary) = extract_boundary(&content_type_raw) {
                parse_multipart(&body, &boundary, &mut fields, &mut files);
            }
        }

        Some(Request {
            method,
            path,
            query,
            headers,
            fields,
            files,
            raw_body,
        })
    }

    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .get(&key.to_ascii_lowercase())
            .map(|s| s.as_str())
    }

    pub fn query(&self, key: &str) -> Option<&str> {
        self.query.get(key).map(|s| s.as_str())
    }

    pub fn has_field(&self, key: &str) -> bool {
        self.fields.contains_key(key)
    }

    pub fn field(&self, key: &str) -> Option<&Json> {
        self.fields.get(key)
    }

    /// Coerce a field to an owned string (numbers/bools stringified).
    pub fn field_str(&self, key: &str) -> Option<String> {
        match self.fields.get(key)? {
            Json::String(s) => Some(s.clone()),
            Json::Null => None,
            other => Some(other.to_string()),
        }
    }

    /// Coerce a field to i64 (accepts JSON numbers or numeric strings).
    pub fn field_i64(&self, key: &str) -> Option<i64> {
        match self.fields.get(key)? {
            Json::Number(n) => n.as_i64(),
            Json::String(s) => s.parse().ok(),
            _ => None,
        }
    }

    /// Return an array field's elements, if present and an array.
    pub fn field_array(&self, key: &str) -> Option<&Vec<Json>> {
        match self.fields.get(key)? {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn file(&self, key: &str) -> Option<&UploadedFile> {
        self.files.get(key)
    }
}

/// A response ready to be written to the wire.
pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, content_type: &str, body: Vec<u8>) -> Response {
        Response {
            status,
            content_type: content_type.to_string(),
            body,
        }
    }

    fn reason(status: u16) -> &'static str {
        match status {
            200 => "OK",
            201 => "Created",
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            422 => "Unprocessable Entity",
            500 => "Internal Server Error",
            _ => "OK",
        }
    }

    /// Serialize to a full HTTP/1.1 response (headers + body).
    pub fn to_bytes(&self) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 {} {}\r\n\
             Content-Type: {}\r\n\
             Content-Length: {}\r\n\
             Access-Control-Allow-Origin: *\r\n\
             Access-Control-Allow-Headers: *\r\n\
             Access-Control-Allow-Methods: GET, POST, PUT, DELETE, OPTIONS\r\n\
             Connection: close\r\n\r\n",
            self.status,
            Self::reason(self.status),
            self.content_type,
            self.body.len(),
        );
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

/// Decode `%xx` and `+` sequences in a URL component.
pub fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1]);
                let lo = hex_val(bytes[i + 2]);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(h * 16 + l);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        match pair.split_once('=') {
            Some((k, v)) => {
                map.insert(url_decode(k), url_decode(v));
            }
            None => {
                map.insert(url_decode(pair), String::new());
            }
        }
    }
    map
}

fn extract_boundary(content_type: &str) -> Option<String> {
    content_type
        .split(';')
        .find_map(|p| p.trim().strip_prefix("boundary="))
        .map(|b| b.trim_matches('"').to_string())
}

/// Parse a multipart/form-data body into text fields and files.
fn parse_multipart(
    body: &[u8],
    boundary: &str,
    fields: &mut HashMap<String, Json>,
    files: &mut HashMap<String, UploadedFile>,
) {
    let delim = format!("--{}", boundary);
    let sections = split_bytes(body, delim.as_bytes());
    for section in sections {
        // Trim leading CRLF and skip the closing "--" / empty parts.
        let section = trim_crlf(section);
        if section.is_empty() || section == b"--" {
            continue;
        }
        // Split headers from content on the first CRLFCRLF.
        let Some(sep) = find_bytes(section, b"\r\n\r\n") else {
            continue;
        };
        let (raw_headers, rest) = section.split_at(sep);
        let content = trim_crlf(&rest[4..]);

        let header_text = String::from_utf8_lossy(raw_headers);
        let mut name = String::new();
        let mut filename: Option<String> = None;
        let mut ctype = String::new();
        for hl in header_text.split("\r\n") {
            let lower = hl.to_ascii_lowercase();
            if lower.starts_with("content-disposition") {
                name = extract_param(hl, "name").unwrap_or_default();
                filename = extract_param(hl, "filename");
            } else if lower.starts_with("content-type") {
                if let Some((_, v)) = hl.split_once(':') {
                    ctype = v.trim().to_string();
                }
            }
        }
        if name.is_empty() {
            continue;
        }
        match filename {
            Some(fname) if !fname.is_empty() => {
                files.insert(
                    name,
                    UploadedFile {
                        filename: fname,
                        content_type: ctype,
                        data: content.to_vec(),
                    },
                );
            }
            _ => {
                fields.insert(
                    name,
                    Json::String(String::from_utf8_lossy(content).into_owned()),
                );
            }
        }
    }
}

fn extract_param(header: &str, key: &str) -> Option<String> {
    let needle = format!("{}=\"", key);
    let start = header.find(&needle)? + needle.len();
    let rest = &header[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn split_bytes<'a>(data: &'a [u8], sep: &[u8]) -> Vec<&'a [u8]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i + sep.len() <= data.len() {
        if &data[i..i + sep.len()] == sep {
            parts.push(&data[start..i]);
            i += sep.len();
            start = i;
        } else {
            i += 1;
        }
    }
    parts.push(&data[start..]);
    parts
}

fn find_bytes(data: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || data.len() < needle.len() {
        return None;
    }
    (0..=data.len() - needle.len()).find(|&i| &data[i..i + needle.len()] == needle)
}

fn trim_crlf(data: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = data.len();
    while start < end && (data[start] == b'\r' || data[start] == b'\n') {
        start += 1;
    }
    while end > start && (data[end - 1] == b'\r' || data[end - 1] == b'\n') {
        end -= 1;
    }
    &data[start..end]
}
