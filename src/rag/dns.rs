//! Minimal built-in DNS resolver (A records) over UDP, using only `std`.
//!
//! Why hand-roll this: the default HTTP-client resolver goes through libc
//! `getaddrinfo`, which is awkward for fully-static musl builds. By resolving
//! names ourselves and handing reqwest an explicit IP via `.resolve()`, the
//! binary never touches the C resolver — so it stays statically linkable — and
//! we can also retry against specific IPs when a host (behind Cloudflare)
//! answers 403 to one address but not another.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

/// Public recursive resolvers to try, in order (Cloudflare, then Google).
const DNS_SERVERS: &[&str] = &["1.1.1.1:53", "8.8.8.8:53"];

/// Resolve a hostname to its IPv4 addresses. If `host` is already an IP literal
/// it is returned as-is.
pub fn resolve_a(host: &str) -> Result<Vec<Ipv4Addr>, String> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(vec![ip]);
    }
    let query = build_query(host);
    let mut last_err = String::from("no resolver reachable");
    for server in DNS_SERVERS {
        match query_server(server, &query) {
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

/// Build a standard recursive A-record query packet.
fn build_query(host: &str) -> Vec<u8> {
    let mut q = Vec::with_capacity(host.len() + 18);
    q.extend_from_slice(&0x1234u16.to_be_bytes()); // transaction id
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

/// Send a query to one resolver and return the raw response bytes.
fn query_server(server: &str, query: &[u8]) -> Result<Vec<u8>, String> {
    let addr: SocketAddr = server
        .parse()
        .map_err(|_| format!("bad resolver addr: {}", server))?;
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_secs(4))).ok();
    sock.set_write_timeout(Some(Duration::from_secs(4))).ok();
    sock.send_to(query, addr).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 512];
    let (n, _) = sock.recv_from(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf[..n].to_vec())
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
