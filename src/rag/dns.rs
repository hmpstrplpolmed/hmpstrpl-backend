//! Minimal built-in DNS resolver (A records) over **DNS-over-HTTPS** (RFC 8484).
//!
//! Why DoH instead of plain UDP:53: many networks (notably a lot of Indonesian
//! ISPs) transparently hijack all port-53 traffic and answer with a filtering
//! resolver, so a query "to 1.1.1.1" never actually reaches Cloudflare and
//! comes back pointing at an ISP block server. Wrapping the exact same DNS
//! wire-format query in HTTPS to an **IP-literal** endpoint dodges that: the
//! request rides port 443, and using a literal IP means we don't need DNS to
//! bootstrap DNS (no chicken-and-egg). Cloudflare's and Google's certs carry
//! those IPs as SANs, so TLS still validates.
//!
//! We still resolve names ourselves and hand reqwest an explicit IP via
//! `.resolve()` at the call site, which keeps the binary free of the libc
//! resolver (static musl builds) and lets us retry address-by-address.

use std::net::Ipv4Addr;
use std::time::Duration;

/// DoH endpoints to try, in order (Cloudflare, then Google). IP literals so we
/// never need DNS to find the resolver; both certs include these IPs as SANs.
const DOH_ENDPOINTS: &[&str] = &["https://1.1.1.1/dns-query", "https://8.8.8.8/dns-query"];

/// Resolve a hostname to its IPv4 addresses. If `host` is already an IP literal
/// it is returned as-is.
pub async fn resolve_a(host: &str) -> Result<Vec<Ipv4Addr>, String> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(vec![ip]);
    }
    let query = build_query(host);
    let mut last_err = String::from("no resolver reachable");
    for endpoint in DOH_ENDPOINTS {
        match query_doh(endpoint, &query).await {
            Ok(resp) => match parse_answers(&resp) {
                Ok(ips) if !ips.is_empty() => return Ok(ips),
                Ok(_) => last_err = "no A records in response".into(),
                Err(e) => last_err = e,
            },
            Err(e) => last_err = e,
        }
    }
    Err(format!("DNS resolve failed for {}: {}", host, last_err))
}

/// Build a standard recursive A-record query packet. Transaction id is 0 as
/// recommended by RFC 8484 §4.1 (aids DoH response caching).
fn build_query(host: &str) -> Vec<u8> {
    let mut q = Vec::with_capacity(host.len() + 18);
    q.extend_from_slice(&0u16.to_be_bytes()); // transaction id (0 for DoH)
    q.extend_from_slice(&0x0100u16.to_be_bytes()); // flags: recursion desired
    q.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    q.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    q.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    q.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    for label in host.trim_end_matches('.').split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            continue;
        }
        q.push(bytes.len() as u8);
        q.extend_from_slice(bytes);
    }
    q.push(0); // root label terminates QNAME
    q.extend_from_slice(&1u16.to_be_bytes()); // QTYPE = A
    q.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN
    q
}

/// POST a DNS wire-format query to a DoH endpoint and return the raw response
/// bytes (also DNS wire format, per `application/dns-message`).
async fn query_doh(endpoint: &str, query: &[u8]) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .connect_timeout(Duration::from_secs(4))
        .build()
        .map_err(|e| format!("client build: {}", e))?;

    let resp = client
        .post(endpoint)
        .header("Content-Type", "application/dns-message")
        .header("Accept", "application/dns-message")
        .body(query.to_vec())
        .send()
        .await
        .map_err(|e| format!("doh request: {}", e))?;

    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| format!("doh body: {}", e))?;
    if !status.is_success() {
        return Err(format!("doh HTTP {}", status.as_u16()));
    }
    Ok(body.to_vec())
}

/// Parse A records out of a DNS response, following name-compression pointers.
fn parse_answers(resp: &[u8]) -> Result<Vec<Ipv4Addr>, String> {
    if resp.len() < 12 {
        return Err("truncated DNS header".into());
    }
    let qd = u16::from_be_bytes([resp[4], resp[5]]) as usize;
    let an = u16::from_be_bytes([resp[6], resp[7]]) as usize;
    let mut pos = 12;

    for _ in 0..qd {
        pos = skip_name(resp, pos)?;
        pos += 4; // QTYPE + QCLASS
    }

    let mut ips = Vec::new();
    for _ in 0..an {
        pos = skip_name(resp, pos)?;
        if pos + 10 > resp.len() {
            break;
        }
        let rtype = u16::from_be_bytes([resp[pos], resp[pos + 1]]);
        let rdlen = u16::from_be_bytes([resp[pos + 8], resp[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > resp.len() {
            break;
        }
        if rtype == 1 && rdlen == 4 {
            ips.push(Ipv4Addr::new(
                resp[pos],
                resp[pos + 1],
                resp[pos + 2],
                resp[pos + 3],
            ));
        }
        pos += rdlen;
    }
    Ok(ips)
}

/// Advance past a (possibly compressed) domain name, returning the position of
/// the following field.
fn skip_name(resp: &[u8], mut pos: usize) -> Result<usize, String> {
    loop {
        if pos >= resp.len() {
            return Err("name field overruns packet".into());
        }
        let len = resp[pos];
        if len & 0xC0 == 0xC0 {
            return Ok(pos + 2); // compression pointer ends the name
        } else if len == 0 {
            return Ok(pos + 1);
        } else {
            pos += 1 + len as usize;
        }
    }
}
