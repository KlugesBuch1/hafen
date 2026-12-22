//! What only the window on this PC may do. The guard in auth.rs checks everything below /api/local.
use std::{path::PathBuf, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::{
    auth::Auth,
    autostart,
    command::command,
    config::{App, Config},
};

pub struct Local {
    pub config: PathBuf,
    pub auth: Arc<Auth>,
}

type Error = (StatusCode, String);

fn unprocessable(error: String) -> Error {
    (StatusCode::UNPROCESSABLE_ENTITY, error)
}

pub fn router(local: Local) -> Router {
    Router::new()
        .route("/api/local/settings", get(settings))
        .route("/api/local/autostart", post(set_autostart))
        .route("/api/local/folder", post(pick_folder))
        .route("/api/local/app", post(add_app))
        .route("/api/local/config", post(open_config))
        .with_state(Arc::new(local))
}

#[derive(Serialize)]
struct Settings {
    password: bool,
    autostart: bool,
}

async fn settings(State(local): State<Arc<Local>>) -> Json<Settings> {
    Json(Settings {
        password: local.auth.has_password(),
        autostart: autostart::is_enabled().await,
    })
}

#[derive(Deserialize)]
struct Autostart {
    enabled: bool,
}

async fn set_autostart(
    State(local): State<Arc<Local>>,
    Json(Autostart { enabled }): Json<Autostart>,
) -> Result<(), Error> {
    autostart::set(enabled, &local.config)
        .await
        .map_err(unprocessable)
}

async fn pick_folder() -> Json<Option<PathBuf>> {
    let folder = rfd::AsyncFileDialog::new()
        .set_title("Folder with the compose file")
        .pick_folder()
        .await;
    Json(folder.map(|folder| folder.path().into()))
}

async fn add_app(State(local): State<Arc<Local>>, Json(app): Json<App>) -> Result<(), Error> {
    if !app.folder.is_absolute() {
        return Err(unprocessable("choose the folder of the app".into()));
    }
    Config::add(&local.config, &app).map_err(unprocessable)
}

async fn open_config(State(local): State<Arc<Local>>) -> Result<(), Error> {
    let editor = command("notepad").arg(&local.config).spawn();
    editor
        .map(|_| ())
        .map_err(|e| unprocessable(format!("can't open notepad: {e}")))
}
