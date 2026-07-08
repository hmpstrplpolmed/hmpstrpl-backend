//! Web search tool for the AI, backed by DuckDuckGo's HTML endpoints.
//!
//! Cloudflare/DDG answers 403 to requests that "look like a bot". Two levers
//! are used against that:
//!   1. Realistic browser headers (User-Agent, Accept, Sec-Fetch-*).
//!   2. Our built-in DNS resolver (`rag::dns`) resolves the host and we hand
//!      each resolved IP to reqwest via `.resolve()`, retrying address-by-
//!      address. This both keeps the binary static-linkable (no libc resolver)
//!      and lets us dodge a single edge IP that is blocking us.
//!
//! Returns a compact JSON digest (title/url/snippet of the top results) that is
//! fed straight back to the model as the tool result.

use crate::rag::dns;
use crate::{log_info, log_warn};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                          (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
const MAX_RESULTS: usize = 5;

struct SearchResult {
    title: String,
    url: String,
    snippet: String,
}

/// Search the web and return a compact JSON digest of the top results. Tries
/// the `html` endpoint first, then falls back to the lighter `lite` endpoint
/// (different markup) if that 403s or yields nothing.
pub async fn search(query: &str) -> String {
    let query = query.trim();
    if query.is_empty() {
        return json!({"error": "query kosong"}).to_string();
    }
    let q = encode_query(query);

    // Endpoint 1: html.duckduckgo.com/html/
    let mut last_err;
    match fetch_body(
        "html.duckduckgo.com",
        &format!("https://html.duckduckgo.com/html/?q={}&kl=id-id", q),
    )
    .await
    {
        Ok(body) => {
            let results = parse_html_results(&body);
            if !results.is_empty() {
                log_info!(
                    "[web_search] '{}' -> {} results (html)",
                    query,
                    results.len()
                );
                return format_results(query, &results);
            }
            last_err = "html: 0 results".to_string();
        }
        Err(e) => last_err = format!("html: {}", e),
    }

    // Endpoint 2 (fallback): lite.duckduckgo.com/lite/
    log_warn!(
        "[web_search] html endpoint failed ({}); trying lite",
        last_err
    );
    match fetch_body(
        "lite.duckduckgo.com",
        &format!("https://lite.duckduckgo.com/lite/?q={}&kl=id-id", q),
    )
    .await
    {
        Ok(body) => {
            let results = parse_lite_results(&body);
            if !results.is_empty() {
                log_info!(
                    "[web_search] '{}' -> {} results (lite)",
                    query,
                    results.len()
                );
                return format_results(query, &results);
            }
            last_err = format!("{}; lite: 0 results", last_err);
        }
        Err(e) => last_err = format!("{}; lite: {}", last_err, e),
    }

    log_warn!("[web_search] '{}' failed: {}", query, last_err);
    json!({ "error": format!("web_search gagal: {}", last_err), "query": query }).to_string()
}

/// Fetch a URL's body, resolving the host with the built-in DNS and trying each
/// resolved IP in turn (then a normal-resolution attempt). Returns the body of
/// the first HTTP 200 response, or the last error.
async fn fetch_body(host: &str, url: &str) -> Result<String, String> {
    let mut attempts: Vec<Option<IpAddr>> = match dns::resolve_a(host) {
        Ok(ips) => ips.into_iter().map(|ip| Some(IpAddr::V4(ip))).collect(),
        Err(e) => {
            log_warn!("built-in DNS failed for {}: {} (falling back)", host, e);
            Vec::new()
        }
    };
    attempts.push(None);

    let mut last_err = String::from("no attempt succeeded");
    for ip in attempts {
        match fetch(ip, host, url).await {
            Ok((200, body)) => return Ok(body),
            Ok((403, _)) => last_err = "403 (Cloudflare/bot block)".into(),
            Ok((status, _)) => last_err = format!("HTTP {}", status),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Perform one GET, optionally pinning the host to a specific resolved IP.
async fn fetch(ip: Option<IpAddr>, host: &str, url: &str) -> Result<(u16, String), String> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(BROWSER_UA);
    if let Some(ip) = ip {
        // Port is ignored by reqwest here; the URL's port (443) is used.
        builder = builder.resolve(host, SocketAddr::new(ip, 443));
    }
    let client = builder
        .build()
        .map_err(|e| format!("client build: {}", e))?;

    let resp = client
        .get(url)
        .header(
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header("Accept-Language", "id-ID,id;q=0.9,en;q=0.8")
        .header("Sec-Fetch-Dest", "document")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Site", "none")
        .header("Upgrade-Insecure-Requests", "1")
        .send()
        .await
        .map_err(|e| format!("request: {}", e))?;

    let status = resp.status().as_u16();
    let body = resp.text().await.map_err(|e| format!("body: {}", e))?;
    Ok((status, body))
}

/// Extract (title, url, snippet) triples from a DuckDuckGo HTML results page.
fn parse_html_results(body: &str) -> Vec<SearchResult> {
    let mut out = Vec::new();
    for segment in body.split("result__a").skip(1) {
        let href = match extract_attr(segment, "href=\"") {
            Some(h) => h,
            None => continue,
        };
        let title = extract_between(segment, ">", "</a>").unwrap_or_default();
        let snippet = segment
            .find("result__snippet")
            .and_then(|i| extract_between(&segment[i..], ">", "</a>"))
            .unwrap_or_default();

        let url = decode_ddg_url(&href);
        let title = html_unescape(&strip_tags(&title));
        if title.is_empty() || url.is_empty() {
            continue;
        }
        out.push(SearchResult {
            title,
            url,
            snippet: html_unescape(&strip_tags(&snippet)),
        });
        if out.len() >= MAX_RESULTS {
            break;
        }
    }
    out
}

/// Extract results from the `lite` endpoint. Its markup differs: the anchor is
/// `<a rel="nofollow" href="URL" class='result-link'>Title</a>` (href *before*
/// the class) and snippets live in `<td class='result-snippet'>...</td>`.
fn parse_lite_results(body: &str) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = body[from..].find("result-link") {
        let anchor = from + rel;
        from = anchor + "result-link".len();

        // The anchor's href sits just before the class attribute.
        let href = body[..anchor].rfind("href=\"").and_then(|hs| {
            let start = hs + 6;
            body[start..anchor]
                .find('"')
                .map(|e| body[start..start + e].to_string())
        });
        // Title: from the first '>' after the class to '</a>'.
        let title = body[anchor..].find('>').and_then(|gt| {
            let ts = anchor + gt + 1;
            body[ts..]
                .find("</a>")
                .map(|e| body[ts..ts + e].to_string())
        });
        // Snippet: the next result-snippet cell before the following result.
        let next = body[from..]
            .find("result-link")
            .map(|i| from + i)
            .unwrap_or(body.len());
        let snippet = body[anchor..next]
            .find("result-snippet")
            .and_then(|si| {
                let s = anchor + si;
                body[s..].find('>').and_then(|gt| {
                    let ss = s + gt + 1;
                    body[ss..]
                        .find("</td>")
                        .map(|e| body[ss..ss + e].to_string())
                })
            })
            .unwrap_or_default();

        if let (Some(h), Some(t)) = (href, title) {
            let url = decode_ddg_url(&h);
            let title = html_unescape(&strip_tags(&t));
            if !title.is_empty() && !url.is_empty() {
                out.push(SearchResult {
                    title,
                    url,
                    snippet: html_unescape(&strip_tags(&snippet)),
                });
            }
        }
        if out.len() >= MAX_RESULTS {
            break;
        }
    }
    out
}

/// Render results as compact JSON for the model.
fn format_results(query: &str, results: &[SearchResult]) -> String {
    let items: Vec<_> = results
        .iter()
        .map(|r| json!({ "title": r.title, "url": r.url, "snippet": r.snippet }))
        .collect();
    json!({ "query": query, "results": items }).to_string()
}

// ── small parsing/encoding helpers (no HTML/URL crates, to stay lean) ────────

/// Percent-encode a query string (keep unreserved chars, space -> %20).
fn encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Percent-decode a string (for the `uddg` redirect param). Invalid escapes are
/// left as-is.
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Turn a DuckDuckGo result href into the real target URL. DDG wraps links as
/// `//duckduckgo.com/l/?uddg=<encoded-url>&...`.
fn decode_ddg_url(href: &str) -> String {
    if let Some(idx) = href.find("uddg=") {
        let rest = &href[idx + 5..];
        let enc = rest.split('&').next().unwrap_or(rest);
        return url_decode(enc);
    }
    if let Some(stripped) = href.strip_prefix("//") {
        return format!("https://{}", stripped);
    }
    href.to_string()
}

/// Extract the value of an attribute given its opening `key="` marker.
fn extract_attr(haystack: &str, key: &str) -> Option<String> {
    let start = haystack.find(key)? + key.len();
    let end = haystack[start..].find('"')? + start;
    Some(haystack[start..end].to_string())
}

/// Extract text between the first `open` and the following `close`.
fn extract_between(haystack: &str, open: &str, close: &str) -> Option<String> {
    let start = haystack.find(open)? + open.len();
    let end = haystack[start..].find(close)? + start;
    Some(haystack[start..end].trim().to_string())
}

/// Remove HTML tags (e.g. the `<b>` DDG wraps matched terms in).
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Decode the handful of HTML entities DDG emits.
fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}
