use std::{
    collections::BTreeMap,
    fs,
    net::{IpAddr, UdpSocket},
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
    compose::{self, compose},
    config::{App, Config},
    envfile,
    jobs::{Job, Step, step},
    service,
    stats::{Stats, stats},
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
    containers: Vec<String>,
    windows_service: bool,
    local_only: bool,
    error: Option<String>,
    https: Https,
    action: String,
    running: bool,
    action_error: Option<String>,
}

pub fn router(apps: Apps) -> Router {
    Router::new()
        .route("/api/apps", get(list))
        .route("/api/stats", get(usage))
        .route("/api/apps/{name}/output", get(output))
        .route("/api/apps/{name}/logs", get(logs))
        .route("/api/apps/{name}/env", get(read_env).post(save_env))
        .route("/api/local/apps/{name}/funnel", post(funnel))
        .route("/api/local/apps/{name}/remove", post(remove))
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

/// For what only works with a compose folder.
fn find_compose(apps: &Apps, name: &str) -> Result<Arc<Entry>, Error> {
    let entry = find(apps, name)?;
    if entry.app.windows_service.is_some() {
        return Err((
            StatusCode::NOT_FOUND,
            format!("{name} is a Windows service, this needs a compose app"),
        ));
    }
    Ok(entry)
}

/// Address of this PC in the home network. Connecting a udp socket only picks the route, nothing is sent.
fn network_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("8.8.8.8", 53)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    // with an exit node the route goes through tailscale, which has its own line
    matches!(ip, IpAddr::V4(ip) if ip.is_private()).then_some(ip)
}

async fn usage() -> Result<Json<Stats>, Error> {
    stats()
        .await
        .map(Json)
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))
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
    let (state, error) = match status(&entry.app).await {
        Ok(state) => (Some(state), None),
        Err(error) => (None, Some(error)),
    };
    let https = match &*serve {
        Ok(serve) => tailscale::https(serve, &entry.app),
        Err(error) => Https {
            error: Some(error.clone()),
            ..Https::default()
        },
    };
    let job = entry.job.state();
    AppInfo {
        name: entry.app.name.clone(),
        port: entry.app.port,
        windows_service: entry.app.windows_service.is_some(),
        local_only: state.as_ref().is_some_and(|state| state.local_only),
        status: state.as_ref().map(|state| state.status),
        containers: state.map(|state| state.containers).unwrap_or_default(),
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
    /// Where other devices reach this PC.
    tailscale_ip: Option<String>,
    network_ip: Option<IpAddr>,
}

async fn list(
    State(apps): State<Apps>,
    Extension(IsLocal(local)): Extension<IsLocal>,
) -> Json<AppList> {
    let (entries, error) = apps.entries();
    let (serve, tailscale_ip) = tokio::join!(tailscale::serve(), tailscale::ip());
    let serve = Arc::new(serve);
    let infos = entries
        .iter()
        .map(|entry| info(entry.clone(), serve.clone()));
    let mut infos = infos.collect::<JoinSet<_>>().join_all().await;
    infos.sort_by_key(|info| entries.iter().position(|entry| entry.app.name == info.name));
    Json(AppList {
        apps: infos,
        error,
        local,
        tailscale_ip,
        network_ip: network_ip(),
    })
}

/// Opens an app to the internet. Not one of the normal actions, only the window on this PC may do it.
async fn funnel(State(apps): State<Apps>, Path(name): Path<String>) -> Result<StatusCode, Error> {
    let entry = find(&apps, &name)?;
    tailscale::check_funnel_port(&entry.app).map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))?;
    check_https_port(&entry.app).await?;
    begin(&entry, "funnel")?;
    let steps = vec![tailscale::on(&entry.app, true)];
    tokio::spawn(async move { entry.job.run(entry.app.folder.clone(), steps).await });
    Ok(StatusCode::ACCEPTED)
}

/// Stops an app and takes it off the list. Its folder, .env and volumes are never touched.
/// A Windows service keeps running, Hafen did not install it.
async fn remove(State(apps): State<Apps>, Path(name): Path<String>) -> Result<StatusCode, Error> {
    let entry = find(&apps, &name)?;
    begin(&entry, "remove")?;
    tokio::spawn(async move {
        let result = remove_app(&entry, &apps.path).await;
        entry.job.finish(result);
    });
    Ok(StatusCode::ACCEPTED)
}

async fn remove_app(entry: &Entry, config: &std::path::Path) -> Result<(), String> {
    let app = &entry.app;
    let https = tailscale::https(&tailscale::serve().await?, app);
    let mut steps = Vec::new();
    if app.windows_service.is_none() {
        steps.push(compose(app, &["down"]));
    }
    // nothing to turn off if the port is not served or belongs to something else
    if https.url.is_some() {
        steps.insert(0, tailscale::off(app));
    }
    entry.job.run_steps(&app.folder, steps).await?;
    Config::remove(config, &app.name)?;
    if let Some(file) = &app.override_file {
        // only hafen used it, and a leftover does no harm
        let _ = fs::remove_file(file);
    }
    Ok(())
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
            ..
        } => Err((StatusCode::CONFLICT, error)),
        _ => Ok(()),
    }
}

fn steps(app: &App, action: &str) -> Option<Vec<Step>> {
    if let Some(name) = &app.windows_service {
        match action {
            "start" | "stop" | "restart" => return Some(vec![service::step(action, name)]),
            "update" => return None,
            _ => {}
        }
    }
    Some(match action {
        "start" => vec![compose(app, &["up", "-d"])],
        "stop" => vec![compose(app, &["stop"])],
        "restart" => vec![compose(app, &["up", "-d", "--force-recreate"])],
        "update" => vec![
            if in_git_repo(&app.folder) {
                step(&["git", "pull", "--ff-only"])
            } else {
                compose(app, &["pull", "--ignore-buildable"])
            },
            compose(app, &["build", "--pull"]),
            compose(app, &["up", "-d"]),
        ],
        "https-on" => vec![tailscale::on(app, false)],
        "https-off" => vec![tailscale::off(app)],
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
    let app = &find_compose(&apps, &name)?.app;
    let logs = compose::output(app, &["logs", "--no-color", "--tail", "300"]).await;
    logs.map(Json).map_err(|e| (StatusCode::BAD_GATEWAY, e))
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
    let entry = find_compose(&apps, &name)?;
    let vars =
        envfile::read(&entry.app.folder).and_then(|text| envfile::parse(&text.unwrap_or_default()));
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

async fn save_env(
    State(apps): State<Apps>,
    Path(name): Path<String>,
    Json(changes): Json<BTreeMap<String, String>>,
) -> Result<StatusCode, Error> {
    let entry = find_compose(&apps, &name)?;
    begin(&entry, "credentials")?;
    if let Err(e) = envfile::save(&entry.app.folder, &entry.backups, &changes) {
        entry.job.finish(Err(e.clone()));
        return Err((StatusCode::UNPROCESSABLE_ENTITY, e));
    }
    let steps = vec![compose(&entry.app, &["up", "-d"])];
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
            windows_service: None,
            port: 1,
            https_port: 1,
            override_file: None,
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
    fn service_steps() {
        let app = App {
            name: "x".into(),
            folder: ".".into(),
            windows_service: Some("JellyfinServer".into()),
            port: 8096,
            https_port: 8443,
            override_file: None,
        };
        for action in ["start", "stop", "restart"] {
            assert_eq!(steps(&app, action).unwrap()[0][0], "powershell");
        }
        assert_eq!(steps(&app, "https-on").unwrap()[0][0], "tailscale");
        assert!(steps(&app, "update").is_none());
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
