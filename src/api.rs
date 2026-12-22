use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use serde::Serialize;
use tokio::task::JoinSet;

use crate::{
    config::{App, Config},
    status::{Status, status},
};

#[derive(Serialize)]
struct AppInfo {
    name: String,
    port: u16,
    status: Option<Status>,
    error: Option<String>,
}

pub fn router(config: Config) -> Router {
    Router::new()
        .route("/api/apps", get(list))
        .with_state(Arc::new(config))
}

async fn info(app: App) -> AppInfo {
    let (status, error) = match status(&app.folder).await {
        Ok(status) => (Some(status), None),
        Err(error) => (None, Some(error)),
    };
    AppInfo {
        name: app.name,
        port: app.port,
        status,
        error,
    }
}

async fn list(State(config): State<Arc<Config>>) -> Json<Vec<AppInfo>> {
    let mut infos: Vec<_> = config
        .apps
        .iter()
        .cloned()
        .map(info)
        .collect::<JoinSet<_>>()
        .join_all()
        .await;
    let order = |info: &AppInfo| config.apps.iter().position(|app| app.name == info.name);
    infos.sort_by_key(order);
    Json(infos)
}
