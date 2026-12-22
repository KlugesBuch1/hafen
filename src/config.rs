use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use toml::Spanned;

use crate::service;

#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub name: String,
    /// Folder with the compose file. Empty in the file for a Windows service.
    #[serde(default)]
    pub folder: PathBuf,
    /// Name of a Windows service, for apps that don't run in Docker.
    pub windows_service: Option<String>,
    pub port: u16,
    pub https_port: u16,
    /// Compose file that Hafen adds on top, it changes the port without touching the app's own files.
    pub override_file: Option<PathBuf>,
}

pub const DEFAULT_PORT: u16 = 4700;

fn default_port() -> u16 {
    DEFAULT_PORT
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = read(path)?;
        let mut config = Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let base = path.parent().unwrap_or(Path::new(""));
        for app in &mut config.apps {
            app.folder = base.join(&app.folder);
            app.override_file = app.override_file.as_ref().map(|file| base.join(file));
        }
        Ok(config)
    }

    /// The file with an app added at the end, everything else in it stays as it is.
    pub fn with(path: &Path, app: &App) -> Result<String, String> {
        let new = append(
            &read(path)?,
            app,
            app.folder
                .to_str()
                .ok_or("the folder name is not valid unicode")?,
        );
        Self::parse(&new)?;
        Ok(new)
    }

    pub fn add(path: &Path, app: &App) -> Result<(), String> {
        replace(path, &Self::with(path, app)?)
    }

    /// Takes an app out of the file. Comments around it stay, only those between its own lines go.
    pub fn remove(path: &Path, name: &str) -> Result<(), String> {
        replace(path, &cut(&read(path)?, name)?)
    }

    fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut names = HashSet::new();
        let mut ports = HashSet::from([config.port]);
        let mut https_ports = HashSet::new();
        for app in &config.apps {
            let name = &app.name;
            // names end up in urls and backup paths
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
            {
                return Err(format!(
                    "app name {name:?} may only contain letters, digits, - and _"
                ));
            }
            if !names.insert(name.to_lowercase()) {
                return Err(format!("app {name} is listed twice"));
            }
            if app.folder.as_os_str().is_empty() == app.windows_service.is_none() {
                return Err(format!("{name}: needs either folder or windows_service"));
            }
            if let Some(service) = &app.windows_service
                && !service::valid_name(service)
            {
                return Err(format!(
                    "{name}: {service:?} is not a valid windows_service"
                ));
            }
            if app.port == 0 || app.https_port == 0 {
                return Err(format!("{name}: ports can't be 0"));
            }
            if !ports.insert(app.port) {
                return Err(format!("{name}: port {} is already taken", app.port));
            }
            if !https_ports.insert(app.https_port) {
                return Err(format!(
                    "{name}: https_port {} is already taken",
                    app.https_port
                ));
            }
        }
        Ok(config)
    }
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Never leaves a half written file behind.
fn replace(path: &Path, text: &str) -> Result<(), String> {
    let new = path.with_extension("toml.new");
    let result = fs::write(&new, text).and_then(|_| fs::rename(&new, path));
    result.map_err(|e| format!("{}: {e}", path.display()))
}

fn cut(text: &str, name: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Spans {
        apps: Vec<BTreeMap<String, Spanned<toml::Value>>>,
    }
    let error = || format!("{name} can't be removed from hafen.toml, please edit the file");
    let spans: Spans = toml::from_str(text).map_err(|e| e.to_string())?;
    let is_app = |app: &&BTreeMap<_, Spanned<toml::Value>>| {
        app.get("name")
            .is_some_and(|value| value.get_ref().as_str() == Some(name))
    };
    let app = spans.apps.iter().find(is_app).ok_or_else(error)?;
    let first = app
        .values()
        .map(|value| value.span().start)
        .min()
        .ok_or_else(error)?;
    let last = app
        .values()
        .map(|value| value.span().end)
        .max()
        .ok_or_else(error)?;

    // up to the first value there are only comments and the [[apps]] line
    let mut start = None;
    let mut line_start = 0;
    for line in text[..first].split_inclusive('\n') {
        if line.trim_start().starts_with("[[") {
            start = Some(line_start);
        }
        line_start += line.len();
    }
    let mut start = start.ok_or_else(error)?;
    let end = text[last..].find('\n').map_or(text.len(), |i| last + i + 1);
    // the empty line above goes too, unless it separates what is left
    let rest = text[end..].trim_start_matches('\r');
    if rest.is_empty() || rest.starts_with('\n') {
        for blank in ["\r\n", "\n"] {
            if text[..start].ends_with(&blank.repeat(2)) {
                start -= blank.len();
                break;
            }
        }
    }
    let new = format!("{}{}", &text[..start], &text[end..]);

    let mut expected = Config::parse(text)?;
    expected.apps.retain(|app| app.name != name);
    if Config::parse(&new)? != expected {
        return Err(error());
    }
    Ok(new)
}

fn append(text: &str, app: &App, folder: &str) -> String {
    // a json string is also a valid toml string, single quotes just keep backslashes readable
    let source = if let Some(service) = &app.windows_service {
        format!("windows_service = '{service}'")
    } else if folder.contains('\'') {
        format!("folder = {}", serde_json::json!(folder))
    } else {
        format!("folder = '{folder}'")
    };
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let gap = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let override_file = app
        .override_file
        .as_ref()
        .map(|file| format!("override_file = '{}'\n", file.display()));
    let block = format!(
        "{gap}\n[[apps]]\nname = \"{}\"\n{source}\nport = {}\nhttps_port = {}\n{}",
        app.name,
        app.port,
        app.https_port,
        override_file.unwrap_or_default()
    );
    text.to_string() + &block.replace('\n', newline)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, port: u16, https_port: u16) -> String {
        format!(
            "[[apps]]\nname = '{name}'\nfolder = 'C:\\apps\\{name}'\nport = {port}\nhttps_port = {https_port}\n"
        )
    }

    #[test]
    fn parses_apps() {
        let config = Config::parse(&(app("one", 3000, 8443) + &app("two", 3001, 8444))).unwrap();
        assert_eq!(config.port, 4700);
        assert_eq!(config.apps.len(), 2);
        assert_eq!(config.apps[0].folder, Path::new(r"C:\apps\one"));
        assert_eq!(config.apps[1].https_port, 8444);
    }

    #[test]
    fn example_is_valid() {
        Config::parse(include_str!("../hafen.example.toml")).unwrap();
    }

    #[test]
    fn rejects_bad_configs() {
        for bad in [
            app("../up", 3000, 8443),
            app("", 3000, 8443),
            app("one", 0, 8443),
            app("one", 4700, 8443),
            app("one", 3000, 8443) + &app("ONE", 3001, 8444),
            app("one", 3000, 8443) + &app("two", 3000, 8444),
            app("one", 3000, 8443) + &app("two", 3001, 8443),
            app("one", 3000, 8443) + "typo = 1\n",
            app("one", 3000, 8443) + "windows_service = 'both'\n",
            app("one", 3000, 8443).replace("folder = 'C:\\apps\\one'\n", ""),
            app("one", 3000, 8443).replace("folder = 'C:\\apps\\one'", "windows_service = \"x'\""),
        ] {
            assert!(Config::parse(&bad).is_err(), "accepted:\n{bad}");
        }
    }

    #[test]
    fn appends_apps() {
        for folder in [r"C:\apps\new", r"C:\it's\new"] {
            let new = App {
                name: "new".into(),
                folder: folder.into(),
                windows_service: None,
                port: 3001,
                https_port: 8444,
                override_file: Some("overrides/new.yaml".into()),
            };
            let old = format!("# mine\n{}", app("one", 3000, 8443).trim_end());
            let text = append(&old, &new, folder);
            assert!(text.starts_with(&old));
            assert_eq!(
                Config::parse(&text).unwrap().apps[1].folder,
                Path::new(folder)
            );
            assert_eq!(
                Config::parse(&text).unwrap().apps[1].override_file,
                new.override_file
            );
        }
    }

    #[test]
    fn adds_and_removes_a_service() {
        let new = App {
            name: "jellyfin".into(),
            folder: PathBuf::new(),
            windows_service: Some("JellyfinServer".into()),
            port: 8096,
            https_port: 8444,
            override_file: None,
        };
        let old = app("one", 3000, 8443);
        let text = append(&old, &new, "");
        assert_eq!(Config::parse(&text).unwrap().apps[1], new);
        assert_eq!(cut(&text, "jellyfin").unwrap(), old);
    }

    const FILE: &str = "# my apps\nport = 4700 # hafen\n\n# the first one\n[[apps]] # one\nname = \"one\"\n# not needed later\n\
        folder = 'C:\\one'\nport = 3000\nhttps_port = 8443 # tailnet\n\n# the second one\n[[ apps ]]\nport = 3001\n\
        folder = 'C:\\[[two'\nhttps_port = 8444\nname = 'two'\n\n[[apps]]\nname = 'three'\nfolder = 'x'\nport = 3002\nhttps_port = 8445";

    fn names(text: &str) -> Vec<String> {
        Config::parse(text)
            .unwrap()
            .apps
            .into_iter()
            .map(|app| app.name)
            .collect()
    }

    #[test]
    fn removes_only_the_app() {
        let one = cut(FILE, "one").unwrap();
        assert_eq!(names(&one), ["two", "three"]);
        assert!(one.starts_with(
            "# my apps\nport = 4700 # hafen\n\n# the first one\n\n# the second one\n[[ apps ]]\n"
        ));
        let two = cut(FILE, "two").unwrap();
        assert_eq!(names(&two), ["one", "three"]);
        assert!(two.contains("# the second one\n") && two.contains("# not needed later\n"));
        assert_eq!(names(&cut(FILE, "three").unwrap()), ["one", "two"]);
        assert_eq!(
            names(
                &cut(&one, "two")
                    .and_then(|text| cut(&text, "three"))
                    .unwrap()
            ),
            [""; 0]
        );
        assert!(cut(FILE, "four").is_err());
    }

    #[test]
    fn inline_apps_are_left_alone() {
        let text = "apps = [\n  { name = 'one', folder = 'x', port = 1, https_port = 1 },\n]\n";
        assert_eq!(names(text), ["one"]);
        assert!(cut(text, "one").is_err());
    }

    #[test]
    fn adding_and_removing_gives_the_same_file() {
        let folder = std::env::temp_dir().join(format!("hafen-config-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("hafen.toml");
        let new = |name: &str, port| App {
            name: name.into(),
            folder: "C:\\x".into(),
            windows_service: None,
            port,
            https_port: port,
            override_file: None,
        };
        for old in [
            format!("{FILE}\n"),
            format!("{FILE}\n").replace('\n', "\r\n"),
            "port = 4700\n".into(),
        ] {
            fs::write(&path, &old).unwrap();
            assert!(Config::add(&path, &new("bad name", 5000)).is_err());
            assert!(Config::add(&path, &new("new", 4700)).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), old);
            Config::add(&path, &new("new", 5000)).unwrap();
            let added = fs::read_to_string(&path).unwrap();
            assert!(added.starts_with(&old) && names(&added).contains(&"new".to_string()));
            assert_eq!(
                added.matches('\n').count() - added.matches("\r\n").count(),
                if old.contains('\r') {
                    0
                } else {
                    added.matches('\n').count()
                }
            );
            Config::remove(&path, "new").unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), old);
        }
        fs::remove_dir_all(folder).unwrap();
    }
}
