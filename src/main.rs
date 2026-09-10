mod ai;
mod config;
mod database;
mod discord;
mod handlers;
mod rag;
mod server;
mod spotify;
mod support;
mod utils;
mod instagram;

#[tokio::main]
async fn main() {
    // Show serenity's gateway/HTTP diagnostics (default: warnings + serenity
    // info). Override with e.g. RUST_LOG=serenity=debug.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,serenity=info".into()),
        )
        .init();

    config::init();
    log_info!("Starting HMPS TRPL API");

    if let Err(e) = database::mysql::connect() {
        log_err!("Database connection failed: {}", e);
        std::process::exit(1);
    }
    log_info!("Database connected ({})", config::database_url());

    if let Err(e) = instagram::init_db() {
        log_warn!("Instagram table initialization warning: {}", e);
    }

    if let Err(e) = database::discord::connect() {
        log_err!("Discord AI database connection failed: {}", e);
        std::process::exit(1);
    }
    log_info!(
        "AI memory database connected ({})",
        config::discord_database_url()
    );

    // `server::run()` uses a blocking `TcpListener::incoming()` accept loop, so
    // it must NOT share a task with the Discord gateway — otherwise it starves
    // the gateway future and it never connects (no message events, no mentions).
    // Run the gateway as its own task on the multi-threaded runtime.
    let gateway = tokio::spawn(discord::discord::client());
    server::run().await;
    if let Err(e) = gateway.await {
        log_err!("Discord gateway task ended: {}", e);
    }
}
