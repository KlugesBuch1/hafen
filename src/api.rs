use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::SystemTime,
};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use crate::{
    auth::IsLocal,
    command::capture,
    config::{App, Config},
    envfile,
    jobs::{Job, Step, step},
    status::{Status, status},
    tailscale::{self, Https, Serve},
};

type Apps = Arc<Registry>;
type Error = (StatusCode, String);

struct Entry {
    app: App,
    job: Arc<Job>,
    backups: PathBuf,
}

/// The apps of hafen.toml, read again whenever the file changes.
pub struct Registry {
    path: PathBuf,
    loaded: Mutex<Loaded>,
}

#[derive(Default)]
struct Loaded {
    modified: Option<SystemTime>,
    entries: Vec<Arc<Entry>>,
    error: Option<String>,
}

impl Registry {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            loaded: Mutex::default(),
        }
    }

    fn entries(&self) -> (Vec<Arc<Entry>>, Option<String>) {
        let mut loaded = self.loaded.lock().unwrap();
        let modified = fs::metadata(&self.path)
            .and_then(|meta| meta.modified())
            .ok();
        if modified.is_none() || modified != loaded.modified {
            loaded.modified = modified;
            match Config::load(&self.path) {
                Ok(config) => {
                    loaded.entries = config
                        .apps
                        .into_iter()
                        .map(|app| self.entry(app, &loaded.entries))
                        .collect();
                    loaded.error = None;
                }
                Err(error) => loaded.error = Some(error),
            }
        }
        (loaded.entries.clone(), loaded.error.clone())
    }

    fn entry(&self, app: App, old: &[Arc<Entry>]) -> Arc<Entry> {
        // an action may still be running while the file is edited
        let job = old
            .iter()
            .find(|entry| entry.app.name == app.name)
            .map(|entry| entry.job.clone());
        let backups = self.path.with_file_name("backups").join(&app.name);
        Arc::new(Entry {
            app,
            job: job.unwrap_or_default(),
            backups,
        })
    }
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

pub fn router(apps: Apps) -> Router {
    Router::new()
        .route("/api/apps", get(list))
        .route("/api/apps/{name}/output", get(output))
        .route("/api/apps/{name}/logs", get(logs))
        .route("/api/apps/{name}/env", get(read_env).post(save_env))
        .route("/api/apps/{name}/{action}", post(run_action))
        .with_state(apps)
}

fn find(apps: &Apps, name: &str) -> Result<Arc<Entry>, Error> {
    let entry = apps
        .entries()
        .0
        .into_iter()
        .find(|entry| entry.app.name == name);
    entry.ok_or((StatusCode::NOT_FOUND, "no such app".into()))
}

fn begin(entry: &Entry, action: &str) -> Result<(), Error> {
    let busy = || {
        (
            StatusCode::CONFLICT,
            format!("{} is still busy", entry.app.name),
        )
    };
    entry.job.begin(action).then_some(()).ok_or_else(busy)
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

#[derive(Serialize)]
struct AppList {
    apps: Vec<AppInfo>,
    error: Option<String>,
    local: bool,
}

async fn list(
    State(apps): State<Apps>,
    Extension(IsLocal(local)): Extension<IsLocal>,
) -> Json<AppList> {
    let (entries, error) = apps.entries();
    let serve = Arc::new(tailscale::serve().await);
    let infos = entries
        .iter()
        .map(|entry| info(entry.clone(), serve.clone()));
    let mut infos = infos.collect::<JoinSet<_>>().join_all().await;
    infos.sort_by_key(|info| entries.iter().position(|entry| entry.app.name == info.name));
    Json(AppList {
        apps: infos,
        error,
        local,
    })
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
    begin(&entry, &action)?;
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

fn env_text(app: &App) -> Result<Option<String>, String> {
    match fs::read_to_string(app.folder.join(".env")) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("can't read .env: {e}")),
    }
}

#[derive(Serialize)]
struct EnvVar {
    key: String,
    value: String,
}

async fn read_env(
    State(apps): State<Apps>,
    Path(name): Path<String>,
) -> Result<Json<Vec<EnvVar>>, Error> {
    let entry = find(&apps, &name)?;
    let vars = env_text(&entry.app).and_then(|text| envfile::parse(&text.unwrap_or_default()));
    let vars = vars.map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))?;
    Ok(Json(
        vars.into_iter()
            .map(|var| EnvVar {
                key: var.key,
                value: var.value,
            })
            .collect(),
    ))
}

/// Backups live next to hafen.toml, in the app folder they could end up in its git repo or image.
fn write_env(entry: &Entry, changes: &BTreeMap<String, String>) -> Result<(), String> {
    let old = env_text(&entry.app)?;
    let mut new = old.clone().unwrap_or_default();
    for (key, value) in changes {
        new = envfile::set(&new, key, value)?;
    }
    if let Some(old) = old {
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        fs::create_dir_all(&entry.backups)
            .and_then(|_| fs::write(entry.backups.join(format!("{time}.env")), old))
            .map_err(|e| format!("can't back up .env, nothing was changed: {e}"))?;
    }
    fs::write(entry.app.folder.join(".env"), new).map_err(|e| {
        format!(
            "can't write .env, the old one is in {}: {e}",
            entry.backups.display()
        )
    })
}

async fn save_env(
    State(apps): State<Apps>,
    Path(name): Path<String>,
    Json(changes): Json<BTreeMap<String, String>>,
) -> Result<StatusCode, Error> {
    let entry = find(&apps, &name)?;
    begin(&entry, "credentials")?;
    if let Err(e) = write_env(&entry, &changes) {
        entry.job.finish(Err(e.clone()));
        return Err((StatusCode::UNPROCESSABLE_ENTITY, e));
    }
    let steps = vec![step(&["docker", "compose", "up", "-d"])];
    tokio::spawn(async move { entry.job.run(entry.app.folder.clone(), steps).await });
    Ok(StatusCode::ACCEPTED)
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
    fn reads_the_file_again_when_it_changes() {
        let dir = std::env::temp_dir().join(format!("hafen-reload-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hafen.toml");
        let write = |text: &str, age: u64| {
            fs::write(&path, text).unwrap();
            let time = SystemTime::now() - std::time::Duration::from_secs(age);
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        let app = "[[apps]]\nname = 'one'\nfolder = '.'\nport = 1\nhttps_port = 1\n";
        let registry = Registry::new(path.clone());
        assert!(registry.entries().1.is_some());
        write(app, 30);
        let (entries, error) = registry.entries();
        assert_eq!((entries.len(), error), (1, None));
        assert!(entries[0].job.begin("start"));
        write("broken", 20);
        let (entries, error) = registry.entries();
        assert!(entries.len() == 1 && error.is_some());
        write(app, 10);
        let (entries, error) = registry.entries();
        assert!(error.is_none() && entries[0].job.state().running);
        fs::remove_dir_all(dir).unwrap();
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
