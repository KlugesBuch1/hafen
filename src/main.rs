#![cfg_attr(windows, windows_subsystem = "windows")]

mod api;
mod auth;
mod autostart;
mod command;
mod compose;
mod config;
mod envfile;
mod jobs;
mod local;
mod ports;
mod published;
mod service;
mod stats;
mod status;
mod tailscale;
mod window;

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use auth::Auth;
use axum::{
    Router,
    http::StatusCode,
    middleware,
    response::Html,
    routing::{get, post},
};
use config::Config;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Runtime,
    time::timeout,
};
use window::{Action, Page, Proxy};

fn main() {
    let runtime = Runtime::new().expect("can't start tokio");
    let event_loop = window::event_loop();
    let page = match runtime.block_on(start(event_loop.create_proxy())) {
        Ok(Some(page)) => page,
        // already running, its window is open now
        Ok(None) => return,
        Err(error) => Page::Error(error),
    };
    let data = env::var_os("LOCALAPPDATA")
        .map_or_else(env::temp_dir, PathBuf::from)
        .join("Hafen");
    // passed when windows starts it after a login
    let hidden = env::args().any(|arg| arg == "--hidden") && matches!(page, Page::App { .. });
    window::run(event_loop, page, data, hidden)
}

/// hafen.toml sits next to hafen.exe unless another one is given.
fn config_path() -> Result<PathBuf, String> {
    match env::args_os().skip(1).find(|arg| arg != "--hidden") {
        Some(path) => std::path::absolute(path),
        None => env::current_exe().map(|exe| exe.with_file_name("hafen.toml")),
    }
    .map_err(|e| e.to_string())
}

async fn start(proxy: Proxy) -> Result<Option<Page>, String> {
    let path = config_path()?;
    if !path.exists() {
        fs::write(&path, "port = 4700\n").map_err(|e| format!("{}: {e}", path.display()))?;
    }
    // a broken file is shown in the app, only the port can't be known then
    let port = Config::load(&path).map_or(config::DEFAULT_PORT, |config| config.port);
    if show_running(port).await.is_ok_and(|shown| shown) {
        return Ok(None);
    }
    let auth = Arc::new(Auth::load(path.with_file_name("hafen.password"))?);
    let session = auth.create_session(true);
    serve(&path, port, auth, proxy).await?;
    Ok(Some(Page::App { port, session }))
}

/// Asks a hafen that already runs to open its window.
async fn show_running(port: u16) -> std::io::Result<bool> {
    let ask = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
        let host = format!("127.0.0.1:{port}");
        let request = format!(
            "POST /api/show HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await?;
        let mut response = [0; 12];
        stream.read_exact(&mut response).await?;
        Ok(response == *b"HTTP/1.1 204")
    };
    timeout(Duration::from_secs(2), ask).await?
}

async fn serve(path: &Path, port: u16, auth: Arc<Auth>, proxy: Proxy) -> Result<(), String> {
    let show = async move || {
        let _ = proxy.send_event(Action::Show);
        StatusCode::NO_CONTENT
    };
    let app = Router::new()
        .route("/", get(async || Html(include_str!("index.html"))))
        .route("/api/show", post(show))
        .route("/api/login", post(auth::login))
        .route("/api/logout", post(auth::logout))
        .route("/api/local/password", post(auth::set_password))
        .with_state(auth.clone())
        .merge(local::router(local::Local {
            config: path.into(),
            auth: auth.clone(),
            adding: Default::default(),
        }))
        .merge(api::router(Arc::new(api::Registry::new(path.into()))))
        .layer(middleware::from_fn_with_state(auth, auth::guard));
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("Port {port} can't be used: {e}"))?;
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(())
}
