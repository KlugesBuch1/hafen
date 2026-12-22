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
    command::capture,
    config::{App, Config},
    jobs::{Job, Step, step},
    status::{Status, status},
    tailscale::{self, Https, Serve},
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
    https: Https,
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
        .route("/api/apps/{name}/logs", get(logs))
        .route("/api/apps/{name}/{action}", post(run_action))
        .with_state(Arc::new(apps))
}

fn find(apps: &Apps, name: &str) -> Result<Arc<Entry>, Error> {
    let entry = apps.iter().find(|entry| entry.app.name == name);
    entry
        .cloned()
        .ok_or((StatusCode::NOT_FOUND, "no such app".into()))
}

async fn info(entry: Arc<Entry>, serve: Arc<Result<Serve, String>>) -> AppInfo {
    let (status, error) = match status(&entry.app.folder).await {
        Ok(status) => (Some(status), None),
        Err(error) => (None, Some(error)),
    };
    let https = match &*serve {
        Ok(serve) => tailscale::https(serve, &entry.app),
        Err(error) => Https {
            url: None,
            error: Some(error.clone()),
        },
    };
    let job = entry.job.state();
    AppInfo {
        name: entry.app.name.clone(),
        port: entry.app.port,
        status,
        error,
        https,
        action: job.action,
        running: job.running,
        action_error: job.error,
    }
}

async fn list(State(apps): State<Apps>) -> Json<Vec<AppInfo>> {
    let serve = Arc::new(tailscale::serve().await);
    let infos = apps.iter().map(|entry| info(entry.clone(), serve.clone()));
    let mut infos = infos.collect::<JoinSet<_>>().join_all().await;
    infos.sort_by_key(|info| apps.iter().position(|entry| entry.app.name == info.name));
    Json(infos)
}

fn in_git_repo(folder: &std::path::Path) -> bool {
    folder
        .canonicalize()
        .is_ok_and(|folder| folder.ancestors().any(|dir| dir.join(".git").exists()))
}

async fn check_https_port(app: &App) -> Result<(), Error> {
    let serve = tailscale::serve()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
    match tailscale::https(&serve, app) {
        Https {
            url: None,
            error: Some(error),
        } => Err((StatusCode::CONFLICT, error)),
        _ => Ok(()),
    }
}

fn steps(app: &App, action: &str) -> Option<Vec<Step>> {
    Some(match action {
        "start" => vec![step(&["docker", "compose", "up", "-d"])],
        "stop" => vec![step(&["docker", "compose", "stop"])],
        "restart" => vec![step(&["docker", "compose", "up", "-d", "--force-recreate"])],
        "update" => vec![
            if in_git_repo(&app.folder) {
                step(&["git", "pull", "--ff-only"])
            } else {
                step(&["docker", "compose", "pull", "--ignore-buildable"])
            },
            step(&["docker", "compose", "build", "--pull"]),
            step(&["docker", "compose", "up", "-d"]),
        ],
        "https-on" => {
            let port = format!("--https={}", app.https_port);
            vec![step(&[
                "tailscale",
                "serve",
                "--bg",
                "--yes",
                &port,
                &tailscale::target(app),
            ])]
        }
        "https-off" => {
            vec![step(&[
                "tailscale",
                "serve",
                &format!("--https={}", app.https_port),
                "off",
            ])]
        }
        _ => return None,
    })
}

async fn run_action(
    State(apps): State<Apps>,
    Path((name, action)): Path<(String, String)>,
) -> Result<StatusCode, Error> {
    let entry = find(&apps, &name)?;
    let steps =
        steps(&entry.app, &action).ok_or((StatusCode::NOT_FOUND, "no such action".into()))?;
    if action.starts_with("https-") {
        check_https_port(&entry.app).await?;
    }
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

async fn logs(State(apps): State<Apps>, Path(name): Path<String>) -> Result<Json<String>, Error> {
    let folder = &find(&apps, &name)?.app.folder;
    let logs = capture(
        folder,
        "docker",
        &["compose", "logs", "--no-color", "--tail", "300"],
    )
    .await;
    logs.map(Json).map_err(|e| (StatusCode::BAD_GATEWAY, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(folder: &std::path::Path) -> Vec<String> {
        let app = App {
            name: "x".into(),
            folder: folder.into(),
            port: 1,
            https_port: 1,
        };
        steps(&app, "update")
            .unwrap()
            .iter()
            .map(|step| step.join(" "))
            .collect()
    }

    #[test]
    fn update_steps() {
        let repo = std::env::temp_dir().join(format!("hafen-steps-{}", std::process::id()));
        std::fs::create_dir_all(repo.join("deploy")).unwrap();
        let rest = ["docker compose build --pull", "docker compose up -d"];
        let plain = update(&repo.join("deploy"));
        std::fs::create_dir(repo.join(".git")).unwrap();
        let git = update(&repo.join("deploy"));
        std::fs::remove_dir_all(&repo).unwrap();
        assert_eq!(plain[0], "docker compose pull --ignore-buildable");
        assert_eq!(plain[1..], rest);
        assert_eq!(git[0], "git pull --ff-only");
        assert_eq!(git[1..], rest);
    }
}
