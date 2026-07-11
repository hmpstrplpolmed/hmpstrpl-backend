//! Live, manually-run test for the RAG web search (`rag::searcher`).
//!
//! It reuses the *actual* searcher/DNS source via `#[path]` (with lightweight
//! stand-in log macros), so what you exercise here is exactly the code the bot
//! runs — no drift between the test and production.
//!
//! Run it (needs the network):
//!
//!     cargo run --example rag_test                 # default query
//!     cargo run --example rag_test -- "rust vs c++ perbedaan"
//!
//! What it does:
//!   1. Resolves the search hosts with the built-in DNS.
//!   2. Runs a full search (brave → ddg html → ddg lite fallback) + opens the
//!      top pages (JS-only pages retried via the r.jina.ai renderer).
//!   3. Pretty-prints the JSON the model would receive.

// Stand-in logging so the included modules compile outside the main crate.
// (In the real bot these are the colored `crate::log_*` macros.)
#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => { println!("[INFO] {}", format!($($arg)*)) };
}
#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => { println!("[WARN] {}", format!($($arg)*)) };
}
#[macro_export]
macro_rules! log_err {
    ($($arg:tt)*) => { eprintln!("[ERR ] {}", format!($($arg)*)) };
}

// Pull in the real source directly. These live at the crate root so their
// `#[path]` base is `test/` (a real dir) and `../src/...` resolves cleanly.
#[path = "../src/rag/dns.rs"]
pub mod dns_src;
#[path = "../src/rag/searcher.rs"]
pub mod searcher_src;

// searcher.rs refers to `crate::rag::dns`, so expose that exact path via re-export.
mod rag {
    pub use crate::dns_src as dns;
    pub use crate::searcher_src as searcher;
}

#[tokio::main]
async fn main() {
    let query = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let query = if query.trim().is_empty() {
        "dokumentasi resmi Rust dan C++".to_string()
    } else {
        query
    };

    println!("=== 1) built-in DNS resolve ===");
    for host in [
        "search.brave.com",
        "html.duckduckgo.com",
        "lite.duckduckgo.com",
    ] {
        match rag::dns::resolve_a(host).await {
            Ok(ips) => println!("  {host} -> {ips:?}"),
            Err(e) => println!("  {host} -> ERR: {e}"),
        }
    }

    println!("\n=== 2) search + open top pages ===");
    println!("  query: {query}\n");
    let started = std::time::Instant::now();
    let raw = rag::searcher::search(&query).await;
    let elapsed = started.elapsed();

    println!("\n=== 3) result JSON (what the model receives) ===");
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or(raw));
            let n = v["results"].as_array().map(|a| a.len()).unwrap_or(0);
            let opened = v["results"]
                .as_array()
                .map(|a| a.iter().filter(|r| r.get("content").is_some()).count())
                .unwrap_or(0);
            println!("\nsummary: {n} results, {opened} page(s) opened, took {elapsed:.1?}");
            if v.get("error").is_some() {
                println!(
                    "=> search FAILED (see [WARN]/[INFO] lines above for the per-attempt reason)"
                );
            }
        }
        Err(_) => println!("{raw}"),
    }
}
