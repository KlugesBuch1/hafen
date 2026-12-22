use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use crate::{
    config::{App, Config},
    jobs::{Job, Step, step},
    status::{Status, status},
};

type Apps = Arc<Vec<Arc<Entry>>>;
type Error = (StatusCode, String);

struct Entry {
    app: App,
    job: Job,
}

#[derive(Serialize)]
struct AppInfo {
    name: String,
    port: u16,
    status: Option<Status>,
    error: Option<String>,
    action: String,
    running: bool,
    action_error: Option<String>,
}

pub fn router(config: Config) -> Router {
    let apps = config
        .apps
        .into_iter()
        .map(|app| {
            Arc::new(Entry {
                app,
                job: Job::default(),
            })
        })
        .collect();
    Router::new()
        .route("/api/apps", get(list))
        .route("/api/apps/{name}/output", get(output))
        .route("/api/apps/{name}/{action}", post(run_action))
        .with_state(Arc::new(apps))
}

fn find(apps: &Apps, name: &str) -> Result<Arc<Entry>, Error> {
    let entry = apps.iter().find(|entry| entry.app.name == name);
    entry
        .cloned()
        .ok_or((StatusCode::NOT_FOUND, "no such app".into()))
}

async fn info(entry: Arc<Entry>) -> AppInfo {
    let (status, error) = match status(&entry.app.folder).await {
        Ok(status) => (Some(status), None),
        Err(error) => (None, Some(error)),
    };
    let job = entry.job.state();
    AppInfo {
        name: entry.app.name.clone(),
        port: entry.app.port,
        status,
        error,
        action: job.action,
        running: job.running,
        action_error: job.error,
    }
}

async fn list(State(apps): State<Apps>) -> Json<Vec<AppInfo>> {
    let mut infos: Vec<_> = apps
        .iter()
        .cloned()
        .map(info)
        .collect::<JoinSet<_>>()
        .join_all()
        .await;
    infos.sort_by_key(|info| apps.iter().position(|entry| entry.app.name == info.name));
    Json(infos)
}

fn steps(action: &str) -> Option<Vec<Step>> {
    Some(match action {
        "start" => vec![step(&["docker", "compose", "up", "-d"])],
        "stop" => vec![step(&["docker", "compose", "stop"])],
        "restart" => vec![step(&["docker", "compose", "up", "-d", "--force-recreate"])],
        "update" => vec![
            step(&["git", "pull", "--ff-only"]),
            step(&["docker", "compose", "build", "--pull"]),
            step(&["docker", "compose", "up", "-d"]),
        ],
        _ => return None,
    })
}

async fn run_action(
    State(apps): State<Apps>,
    Path((name, action)): Path<(String, String)>,
) -> Result<StatusCode, Error> {
    let entry = find(&apps, &name)?;
    let steps = steps(&action).ok_or((StatusCode::NOT_FOUND, "no such action".into()))?;
    if !entry.job.begin(&action) {
        return Err((StatusCode::CONFLICT, format!("{name} is still busy")));
    }
    tokio::spawn(async move { entry.job.run(entry.app.folder.clone(), steps).await });
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
struct From {
    from: usize,
}

#[derive(Serialize)]
struct Output {
    running: bool,
    error: Option<String>,
    lines: Vec<String>,
}

async fn output(
    State(apps): State<Apps>,
    Path(name): Path<String>,
    Query(From { from }): Query<From>,
) -> Result<Json<Output>, Error> {
    let job = find(&apps, &name)?.job.state();
    let lines = job.lines.into_iter().skip(from).collect();
    Ok(Json(Output {
        running: job.running,
        error: job.error,
        lines,
    }))
}
