mod config;
mod database;
mod handlers;
mod server;
mod support;
mod utils;

fn main() {
    config::init();
    log_info!("Starting HMPS TRPL API");

    if let Err(e) = database::mysql::connect() {
        log_err!("Database connection failed: {}", e);
        std::process::exit(1);
    }
    log_info!("Database connected ({})", config::database_url());

    server::run();
}
