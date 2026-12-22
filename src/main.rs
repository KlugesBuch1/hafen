mod api;
mod auth;
mod command;
mod config;
mod envfile;
mod jobs;
mod status;
mod tailscale;

use std::{
    env,
    path::{Path, PathBuf},
    process,
};

use axum::{response::Html, routing::get};
use config::Config;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    if let Err(e) = start().await {
        eprintln!("{e}");
        process::exit(1);
    }
}

async fn start() -> Result<(), String> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let command = args
        .first()
        .filter(|arg| ["password"].contains(&arg.as_str()))
        .cloned();
    if command.is_some() {
        args.remove(0);
    }
    if args.len() > 1 {
        return Err("usage: hafen [password] [path to hafen.toml]".into());
    }
    let path = PathBuf::from(args.pop().unwrap_or("hafen.toml".into()));
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    match command.as_deref() {
        Some("password") => auth::set_password(&path.with_file_name("hafen.password")),
        _ => serve(&path).await,
    }
}

async fn serve(path: &Path) -> Result<(), String> {
    let config = Config::load(path)?;
    let port = config.port;
    let app = api::router(config, path.with_file_name("backups"))
        .route("/", get(async || Html(include_str!("index.html"))));
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("port {port}: {e}"))?;
    println!("hafen on http://127.0.0.1:{port}");
    axum::serve(listener, app).await.map_err(|e| e.to_string())
}
