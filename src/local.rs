//! What only the window on this PC may do. The guard in auth.rs checks everything below /api/local.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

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
    compose,
    config::{App, Config},
    ports::{self, Used, first_free},
    published::{Change, Ports, Published, set_port, undo},
    status::status,
    tailscale,
};

pub struct Local {
    pub config: PathBuf,
    pub auth: Arc<Auth>,
    pub adding: tokio::sync::Mutex<()>,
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
        .route("/api/local/ports", post(suggest_ports))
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

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    folder: PathBuf,
    /// Instead of the folder.
    windows_service: Option<String>,
    /// Which published port belongs to the web page, only needed if there are several.
    service: Option<String>,
    target: Option<u16>,
}

#[derive(Deserialize)]
struct NewApp {
    name: String,
    port: u16,
    https_port: u16,
    #[serde(flatten)]
    choice: Choice,
}

#[derive(Serialize)]
struct Suggestion {
    published: Vec<Published>,
    port: Option<u16>,
    https_port: u16,
    note: Option<String>,
}

/// Everything there is to know about a folder before it becomes an app.
struct Candidate {
    app: App,
    ports: Ports,
    published: Vec<Published>,
    chosen: Option<Published>,
    used: Used,
}

impl Candidate {
    /// `port` is the one the user wants, it also tells which published port is meant.
    async fn read(config: &Config, choice: Choice, port: Option<u16>) -> Result<Self, String> {
        let folder = choice.folder;
        if !folder.is_absolute() || !folder.is_dir() {
            return Err(format!("the folder {} does not exist", folder.display()));
        }
        if !compose::has_file(&folder) {
            return Err(format!("there is no compose file in {}", folder.display()));
        }
        let same = |app: &&App| {
            app.windows_service.is_none()
                && app
                    .folder
                    .canonicalize()
                    .is_ok_and(|other| folder.canonicalize().ok() == Some(other))
        };
        if let Some(app) = config.apps.iter().find(same) {
            return Err(format!("this folder is already in Hafen as {}", app.name));
        }
        let app = App {
            name: String::new(),
            folder,
            windows_service: None,
            port: 0,
            https_port: 0,
            override_file: None,
        };
        let ports = Ports::read(&app).await?;
        let mut used = Used::collect(config, Some(&ports.project)).await?;
        let published = ports.list();
        let is_chosen = |p: &&Published| {
            Some(&p.service) == choice.service.as_ref() && Some(p.target) == choice.target
        };
        let chosen = match &published[..] {
            [only] => Some(only),
            several => several
                .iter()
                .find(is_chosen)
                .or(several.iter().find(|p| p.port.is_some() && p.port == port)),
        };
        let chosen = chosen.cloned();
        for port in published
            .iter()
            .filter(|p| Some(*p) != chosen.as_ref())
            .filter_map(|p| p.port)
        {
            used.add(port, "another port of this app");
        }
        Ok(Self {
            app,
            ports,
            published,
            chosen,
            used,
        })
    }
}

async fn suggest_ports(
    State(local): State<Arc<Local>>,
    Json(choice): Json<Choice>,
) -> Result<Json<Suggestion>, Error> {
    let config = Config::load(&local.config).map_err(unprocessable)?;
    if choice.windows_service.is_some() {
        let used = Used::collect(&config, None).await.map_err(unprocessable)?;
        let https_port =
            first_free(ports::FIRST_HTTPS, |port| used.https(port)).map_err(unprocessable)?;
        return Ok(Json(Suggestion {
            published: Vec::new(),
            port: None,
            https_port,
            note: Some("Enter the port the service listens on, Hafen can't change it.".into()),
        }));
    }
    let Candidate {
        published,
        chosen,
        used,
        ..
    } = Candidate::read(&config, choice, None)
        .await
        .map_err(unprocessable)?;
    let mut note = None;
    let port = match chosen.as_ref().map(|chosen| chosen.port) {
        None if published.is_empty() => {
            note = Some(
                "The compose file publishes no port. Enter the one the app listens on.".to_string(),
            );
            None
        }
        None => {
            note = Some(
                "The compose file publishes several ports. Choose the one with the web page."
                    .to_string(),
            );
            None
        }
        Some(None) => Some(first_free(ports::FIRST_LOCAL, |port| used.local(port))),
        Some(Some(port)) => match used.local(port) {
            None => Some(Ok(port)),
            Some(who) => {
                note = Some(format!(
                    "Port {port} from the compose file is used by {who}."
                ));
                let start = if port < 1024 {
                    ports::FIRST_LOCAL
                } else {
                    port
                };
                Some(first_free(start, |port| used.local(port)))
            }
        },
    };
    let port = port.transpose().map_err(unprocessable)?;
    let blocked = |https| {
        used.https(https)
            .or_else(|| (Some(https) == port).then_some("the local port"))
    };
    let https_port = first_free(ports::FIRST_HTTPS, blocked).map_err(unprocessable)?;
    Ok(Json(Suggestion {
        published,
        port,
        https_port,
        note,
    }))
}

async fn add_app(
    State(local): State<Arc<Local>>,
    Json(new): Json<NewApp>,
) -> Result<Json<String>, Error> {
    // two at once could get the same port
    let _adding = local.adding.lock().await;
    add(&local.config, new)
        .await
        .map(Json)
        .map_err(unprocessable)
}

/// Adds a Windows service. It holds its port already, so that one is not checked.
async fn add_service(path: &Path, config: &Config, new: NewApp) -> Result<String, String> {
    let app = App {
        name: new.name,
        folder: PathBuf::new(),
        windows_service: new.choice.windows_service,
        port: new.port,
        https_port: new.https_port,
        override_file: None,
    };
    // catches bad names before one is used in a command
    Config::with(path, &app)?;
    status(&app).await?;
    check_https(&app, &Used::collect(config, None).await?).await?;
    Config::add(path, &app)?;
    Ok(String::new())
}

/// The https port has to be free, or serve this very app already.
async fn check_https(app: &App, used: &Used) -> Result<(), String> {
    if let Some(who) = used
        .https(app.https_port)
        .or_else(|| (app.port == app.https_port).then_some("the local port"))
        && tailscale::https(&tailscale::serve().await?, app)
            .url
            .is_none()
    {
        return Err(format!("https port {} is used by {who}", app.https_port));
    }
    Ok(())
}

/// Adds the app and returns how its port was set.
async fn add(path: &Path, new: NewApp) -> Result<String, String> {
    let config = Config::load(path)?;
    if new.choice.windows_service.is_some() {
        return add_service(path, &config, new).await;
    }
    let Candidate {
        mut app,
        ports,
        published,
        chosen,
        used,
    } = Candidate::read(&config, new.choice, Some(new.port)).await?;
    app.name = new.name;
    app.port = new.port;
    app.https_port = new.https_port;
    // catches a bad name before anything is changed
    Config::with(path, &app)?;
    if let Some(who) = used.local(app.port) {
        return Err(format!("port {} is used by {who}", app.port));
    }
    check_https(&app, &used).await?;
    let Some(chosen) = chosen else {
        if !published.is_empty() {
            return Err(
                "the compose file publishes several ports, choose the one with the web page".into(),
            );
        }
        Config::add(path, &app)?;
        return Ok(String::new());
    };
    let base = path.parent().unwrap_or(Path::new(""));
    let change = set_port(&mut app, &ports, &chosen, new.port, base).await?;
    let mut saved = app.clone();
    // relative, so the folder of Hafen can be moved
    saved.override_file = app
        .override_file
        .as_ref()
        .and_then(|file| file.strip_prefix(base).ok())
        .map(Into::into);
    if let Err(e) = Config::add(path, &saved) {
        undo(&mut app, &change)?;
        return Err(e);
    }
    Ok(match (change, app.override_file) {
        (Change::Env(name, _), _) => format!(
            "Set {name}={} in .env. Press Start to use the port.",
            new.port
        ),
        (Change::Override, Some(file)) => {
            format!(
                "Set the port to {} in {}. Press Start to use it.",
                new.port,
                file.display()
            )
        }
        _ => String::new(),
    })
}

async fn open_config(State(local): State<Arc<Local>>) -> Result<(), Error> {
    let editor = command("notepad").arg(&local.config).spawn();
    editor
        .map(|_| ())
        .map_err(|e| unprocessable(format!("can't open notepad: {e}")))
}
