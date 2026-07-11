//! Web search tool for the AI.
//!
//! Backend order: **Brave Search first** (server-rendered HTML, and — unlike
//! DuckDuckGo — not DNS-poisoned by Indonesian ISPs, so it answers fast on the
//! plain system resolver), then DuckDuckGo's `html` and `lite` endpoints as
//! fallbacks; those need the DoH-resolved-IP retry below to get past the ISP
//! block. (Bing was evaluated and rejected: it now serves an empty JS-only
//! shell to non-browser clients, even with primed cookies.)
//!
//! Anti-bot levers used on every fetch:
//!   1. Realistic browser headers (User-Agent, Accept, Sec-Fetch-*).
//!   2. Our built-in DNS resolver (`rag::dns`) resolves the host and we hand
//!      each resolved IP to reqwest via `.resolve()`, retrying address-by-
//!      address. This both keeps the binary static-linkable (no libc resolver)
//!      and lets us dodge a single edge IP that is blocking us.
//!
//! Result pages that render client-side (JS-only SPAs yield a near-empty HTML
//! shell) are retried through the `r.jina.ai` reader proxy, which executes the
//! page's JavaScript in a headless browser and returns the rendered text.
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
const MAX_RESULTS: usize = 10;
/// How many of the top result links to actually open and read.
const PAGES_TO_OPEN: usize = 3;
/// Max characters of extracted page text kept per opened page.
const PAGE_TEXT_LIMIT: usize = 1200;
/// Below this many chars of extracted text a page is treated as a JS-rendered
/// shell and retried through the JS-rendering reader proxy.
const MIN_PAGE_TEXT: usize = 200;

struct SearchResult {
    title: String,
    url: String,
    snippet: String,
    /// Readable text extracted from actually opening the page (RAG step).
    content: Option<String>,
}

/// Search the web, open the top result pages, and return a JSON digest with the
/// extracted page content (RAG). Falls back from the `html` to the `lite`
/// endpoint if the first is blocked or empty.
pub async fn search(query: &str) -> String {
    let query = query.trim();
    if query.is_empty() {
        return json!({"error": "query kosong"}).to_string();
    }

    let mut results = match run_search(query).await {
        Ok(r) => r,
        Err(e) => {
            log_warn!("[web_search] '{}' failed: {}", query, e);
            return json!({ "error": format!("web_search gagal: {}", e), "query": query })
                .to_string();
        }
    };

    // RAG step: actually open the top links and extract readable page text.
    for r in results.iter_mut().take(PAGES_TO_OPEN) {
        match fetch_page_text(&r.url).await {
            Ok(text) if !text.is_empty() => r.content = Some(text),
            Ok(_) => {}
            Err(e) => log_info!("[web_search] could not open {}: {}", r.url, e),
        }
    }

    format_results(query, &results)
}

/// Query the backends in order — Brave, then DuckDuckGo html, then DDG lite —
/// returning the first non-empty batch of parsed results.
async fn run_search(query: &str) -> Result<Vec<SearchResult>, String> {
    let q = encode_query(query);

    // 1) Brave: server-rendered HTML, reachable via plain system DNS on
    //    networks that poison DDG's records (no 6s dead attempt first).
    match fetch_body(
        "search.brave.com",
        &format!("https://search.brave.com/search?q={}", q),
    )
    .await
    {
        Ok(body) => {
            let results = parse_brave_results(&body);
            if !results.is_empty() {
                log_info!(
                    "[web_search] '{}' -> {} results (brave)",
                    query,
                    results.len()
                );
                return Ok(results);
            }
            log_warn!("[web_search] brave: 0 results; trying ddg html");
        }
        Err(e) => log_warn!("[web_search] brave failed ({}); trying ddg html", e),
    }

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
                return Ok(results);
            }
            log_warn!("[web_search] html: 0 results; trying lite");
        }
        Err(e) => log_warn!("[web_search] html endpoint failed ({}); trying lite", e),
    }

    match fetch_body(
        "lite.duckduckgo.com",
        &format!("https://lite.duckduckgo.com/lite/?q={}&kl=id-id", q),
    )
    .await
    {
        Ok(body) => {
            let results = parse_lite_results(&body);
            if results.is_empty() {
                return Err("all backends returned 0 results".into());
            }
            log_info!(
                "[web_search] '{}' -> {} results (lite)",
                query,
                results.len()
            );
            Ok(results)
        }
        Err(e) => Err(format!("all backends failed (last: {})", e)),
    }
}

/// Fetch a URL's body. Tries **system resolution first** (matches the browser
/// and is the most reliable path), then falls back to our built-in-DNS IPs —
/// which keeps things working on static musl builds without pinning a possibly
/// geo-wrong IP up front. Logs each attempt so failures are diagnosable.
async fn fetch_body(host: &str, url: &str) -> Result<String, String> {
    let mut attempts: Vec<Option<IpAddr>> = vec![None];
    if let Ok(ips) = dns::resolve_a(host).await {
        attempts.extend(ips.into_iter().map(|ip| Some(IpAddr::V4(ip))));
    }

    let mut last_err = String::from("no attempt");
    for ip in attempts {
        let via = ip
            .map(|i| i.to_string())
            .unwrap_or_else(|| "system-dns".into());
        match fetch(ip, host, url).await {
            Ok((200, body)) => return Ok(body),
            Ok((status, _)) => {
                last_err = format!("HTTP {}", status);
                log_info!("[web_search] {} via {} -> {}", host, via, last_err);
            }
            Err(e) => {
                log_info!("[web_search] {} via {} -> {}", host, via, e);
                last_err = e;
            }
        }
    }
    Err(last_err)
}

/// Perform one GET, optionally pinning the host to a specific resolved IP.
async fn fetch(ip: Option<IpAddr>, host: &str, url: &str) -> Result<(u16, String), String> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(6))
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
        // Client hints a real Chrome 124 always sends; their absence is a strong
        // bot signal to Cloudflare et al.
        .header(
            "sec-ch-ua",
            "\"Chromium\";v=\"124\", \"Google Chrome\";v=\"124\", \"Not-A.Brand\";v=\"99\"",
        )
        .header("sec-ch-ua-mobile", "?0")
        .header("sec-ch-ua-platform", "\"Linux\"")
        .header("Sec-Fetch-Dest", "document")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Site", "none")
        .header("Sec-Fetch-User", "?1")
        .header("Upgrade-Insecure-Requests", "1")
        .send()
        .await
        .map_err(|e| format!("request: {}", err_chain(&e)))?;

    let status = resp.status().as_u16();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("body: {}", err_chain(&e)))?;
    Ok((status, body))
}

/// Format an error with its full `source()` chain. reqwest's `Display` alone is
/// just "error sending request for url (…)" — the root cause (connect timeout,
/// TLS failure, connection reset, …) that actually explains the failure lives
/// in the chain.
fn err_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(cause) = src {
        s.push_str(": ");
        s.push_str(&cause.to_string());
        src = cause.source();
    }
    s
}

/// Open a result URL and extract readable text (scripts/styles/tags removed).
/// Pages that come back as a JS-only shell (SPAs render client-side, so plain
/// HTTP sees almost no text) are retried through `r.jina.ai`, a public reader
/// proxy that executes the page's JavaScript headlessly and returns the
/// rendered content as plain text/markdown.
async fn fetch_page_text(url: &str) -> Result<String, String> {
    let host = host_of(url).ok_or_else(|| "bad url".to_string())?;
    let direct = match fetch_body(&host, url).await {
        Ok(body) => extract_readable_text(&body),
        Err(e) => {
            log_info!("[web_search] direct fetch of {} failed: {}", url, e);
            String::new()
        }
    };
    if direct.len() >= MIN_PAGE_TEXT {
        log_info!("[web_search] Body {:?}", direct);
        log_info!("[web_search] opened {} ({} chars)", url, direct.len());
        return Ok(direct);
    }

    // The proxy already returns rendered text (not HTML), so just collapse
    // whitespace and truncate — no tag stripping needed.
    match fetch_body("r.jina.ai", &format!("https://r.jina.ai/{}", url)).await {
        // The proxy reports a blocked/captcha'd target inside a 200 body; that
        // warning text is useless to the model, so treat it as a miss.
        Ok(body) if !body.contains("Warning: Target URL returned error") => {
            // Keep only what follows the proxy's "Markdown Content:" header
            // (before it are Title:/URL Source: metadata lines we already have).
            let content = body
                .split_once("Markdown Content:")
                .map(|(_, c)| c)
                .unwrap_or(&body);
            let rendered: String = content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(PAGE_TEXT_LIMIT)
                .collect();
            if rendered.len() > direct.len() {
                log_info!(
                    "[web_search] opened {} via js-render ({} chars)",
                    url,
                    rendered.len()
                );
                return Ok(rendered);
            }
            fallthrough_direct(url, direct)
        }
        Ok(_) => {
            log_info!(
                "[web_search] js-render of {}: target blocked the proxy",
                url
            );
            fallthrough_direct(url, direct)
        }
        Err(e) => {
            log_info!("[web_search] js-render of {} failed: {}", url, e);
            fallthrough_direct(url, direct)
        }
    }
}

/// Keep whatever thin direct text we have when the JS-render retry didn't help.
fn fallthrough_direct(url: &str, direct: String) -> Result<String, String> {
    if direct.is_empty() {
        Err("no readable text (direct and js-render both empty)".into())
    } else {
        log_info!("[web_search] opened {} ({} chars)", url, direct.len());
        Ok(direct)
    }
}

/// Strip scripts/styles/tags/entities from HTML and return collapsed, truncated
/// readable text.
fn extract_readable_text(html: &str) -> String {
    let no_script = remove_block(html, "<script", "</script>");
    let no_style = remove_block(&no_script, "<style", "</style>");
    // Replace each tag with a space so adjacent block text doesn't glue together.
    let mut spaced = String::with_capacity(no_style.len());
    let mut in_tag = false;
    for c in no_style.chars() {
        match c {
            '<' => {
                in_tag = true;
                spaced.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => spaced.push(c),
            _ => {}
        }
    }
    let text = html_unescape(&spaced);
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(PAGE_TEXT_LIMIT).collect()
}

/// Remove every `open..close` block (case-sensitive) from `s`.
fn remove_block(s: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(open) {
        out.push_str(&rest[..i]);
        match rest[i..].find(close) {
            Some(j) => rest = &rest[i + j + close.len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Extract the host from an absolute URL (`scheme://host[:port]/…`).
fn host_of(url: &str) -> Option<String> {
    let after = url.split("://").nth(1)?;
    let authority = after.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Extract (title, url, snippet) triples from a Brave Search results page. Each
/// organic web result is a `<div class="snippet …" data-type="web">`; inside it
/// the result anchor is the first `href`, the title lives in a
/// `search-snippet-title` div, and the description in a `generic-snippet` div.
/// (Svelte class suffixes like `svelte-14r20fy` change per deploy, so only the
/// stable semantic class names are matched.)
fn parse_brave_results(body: &str) -> Vec<SearchResult> {
    let mut out = Vec::new();
    for segment in body.split("data-type=\"web\"").skip(1) {
        let Some(href) = extract_attr(segment, "href=\"") else {
            continue;
        };
        let title = segment
            .find("search-snippet-title")
            .and_then(|i| extract_between(&segment[i..], ">", "</div>"))
            .unwrap_or_default();
        let title = html_unescape(&strip_tags(&title));
        let snippet = segment
            .find("generic-snippet")
            .and_then(|i| extract_between(&segment[i..], ">", "</div>"))
            .unwrap_or_default();
        // Collapse the whitespace the stripped Svelte comment markers leave.
        let snippet = html_unescape(&strip_tags(&snippet))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if title.is_empty() || !href.starts_with("http") {
            continue;
        }
        out.push(SearchResult {
            title,
            url: href,
            snippet,
            content: None,
        });
        if out.len() >= MAX_RESULTS {
            break;
        }
    }
    out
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
        if title.is_empty() || url.is_empty() || is_ad_url(&url) {
            continue;
        }
        out.push(SearchResult {
            title,
            url,
            snippet: html_unescape(&strip_tags(&snippet)),
            content: None,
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
            if !title.is_empty() && !url.is_empty() && !is_ad_url(&url) {
                out.push(SearchResult {
                    title,
                    url,
                    snippet: html_unescape(&strip_tags(&snippet)),
                    content: None,
                });
            }
        }
        if out.len() >= MAX_RESULTS {
            break;
        }
    }
    out
}

/// Render results as compact JSON for the model, including extracted page
/// content where we managed to open the link.
fn format_results(query: &str, results: &[SearchResult]) -> String {
    let items: Vec<_> = results
        .iter()
        .map(|r| {
            let mut o = json!({ "title": r.title, "url": r.url, "snippet": r.snippet });
            if let Some(content) = &r.content {
                o["content"] = json!(content);
            }
            o
        })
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

/// Detect DuckDuckGo sponsored/ad result links (the `y.js` ad redirects), which
/// are useless as sources and 403 when opened.
fn is_ad_url(url: &str) -> bool {
    url.contains("duckduckgo.com/y.js")
        || url.contains("ad_provider=")
        || url.contains("ad_domain=")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_brave_results() {
        // Trimmed-down copy of Brave's real markup: Svelte comment markers,
        // per-deploy class suffixes, title inside the anchor.
        let body = concat!(
            "<div class=\"snippet  svelte-jmfu5f\" data-pos=\"0\" data-type=\"web\" data-keynav=\"true\">",
            "<div class=\"result-wrapper svelte-x\"><a href=\"https://bluearchive.wiki/wiki/Minigames\" class=\"svelte-y l1\">",
            "<div class=\"title search-snippet-title line-clamp-1 svelte-y\" title=\"Minigames - Blue Archive Wiki\">",
            "Minigames - Blue <b>Archive</b> Wiki</div></a>",
            "<div class=\"generic-snippet svelte-z\"><div class=\"content svelte-z\">",
            "<!--[-1--><!--]--> <!---->Daftar minigame &amp; event.<!----></div></div></div></div>",
            "<div class=\"snippet svelte-jmfu5f\" data-pos=\"1\" data-type=\"web\">",
            "<a href=\"https://example.org/ba\"><div class=\"title search-snippet-title\">Judul Kedua</div></a></div>",
        );
        let r = parse_brave_results(body);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].url, "https://bluearchive.wiki/wiki/Minigames");
        assert_eq!(r[0].title, "Minigames - Blue Archive Wiki");
        assert_eq!(r[0].snippet, "Daftar minigame & event.");
        assert_eq!(r[1].url, "https://example.org/ba");
        assert_eq!(r[1].title, "Judul Kedua");
        assert_eq!(r[1].snippet, "");
    }
}
