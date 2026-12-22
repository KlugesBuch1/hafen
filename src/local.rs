//! What only the window on this PC may do. The guard in auth.rs checks everything below /api/local.
use std::{path::PathBuf, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::{auth::Auth, autostart};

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
