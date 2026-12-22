mod config;

use std::{env, path::PathBuf, process};

use axum::{Router, response::Html, routing::get};
use config::Config;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    let path = PathBuf::from(env::args().nth(1).unwrap_or("hafen.toml".into()));
    if let Err(e) = run(path).await {
        eprintln!("{e}");
        process::exit(1);
    }
}

async fn run(path: PathBuf) -> Result<(), String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let config = Config::load(&path)?;
    let app = Router::new().route("/", get(async || Html(include_str!("index.html"))));
    let listener = TcpListener::bind(("127.0.0.1", config.port))
        .await
        .map_err(|e| format!("port {}: {e}", config.port))?;
    println!(
        "hafen on http://127.0.0.1:{} with {} apps",
        config.port,
        config.apps.len()
    );
    axum::serve(listener, app).await.map_err(|e| e.to_string())
}
