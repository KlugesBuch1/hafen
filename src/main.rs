mod api;
mod auth;
#[cfg(windows)]
mod autostart;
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
    sync::Arc,
};

use auth::Auth;
use axum::{
    Router, middleware,
    response::Html,
    routing::{get, post},
};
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
    let commands = ["password", "autostart", "autostart-off", "background"];
    let command = args
        .first()
        .filter(|arg| commands.contains(&arg.as_str()))
        .cloned();
    if command.is_some() {
        args.remove(0);
    }
    if args.len() > 1 {
        return Err(
            "usage: hafen [password | autostart | autostart-off | background] [path to hafen.toml]"
                .into(),
        );
    }
    let path = PathBuf::from(args.pop().unwrap_or("hafen.toml".into()));
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    match command.as_deref() {
        Some("password") => auth::set_password(&path.with_file_name("hafen.password")),
        #[cfg(windows)]
        Some("autostart") => {
            // nobody sees these errors after a login
            load(&path)?;
            autostart::enable(&path)
        }
        #[cfg(windows)]
        Some("autostart-off") => autostart::disable(),
        #[cfg(windows)]
        Some("background") => autostart::background(&path),
        Some(command) => Err(format!("{command} only works on Windows")),
        None => serve(&path).await,
    }
}

fn load(path: &Path) -> Result<(Config, Auth), String> {
    Ok((
        Config::load(path)?,
        Auth::load(&path.with_file_name("hafen.password"))?,
    ))
}

async fn serve(path: &Path) -> Result<(), String> {
    let (config, auth) = load(path)?;
    let auth = Arc::new(auth);
    let port = config.port;
    let app = Router::new()
        .route("/", get(async || Html(include_str!("index.html"))))
        .route("/api/login", post(auth::login))
        .route("/api/logout", post(auth::logout))
        .with_state(auth.clone())
        .merge(api::router(Arc::new(api::Registry::new(path.into()))))
        .layer(middleware::from_fn_with_state(auth, auth::guard));
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("port {port}: {e}"))?;
    println!("hafen on http://127.0.0.1:{port}");
    axum::serve(listener, app).await.map_err(|e| e.to_string())
}
