use std::{collections::HashSet, fs, path::Path, path::PathBuf};

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub name: String,
    pub folder: PathBuf,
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

fn append(text: &str, app: &App, folder: &str) -> String {
    // a json string is also a valid toml string, single quotes just keep backslashes readable
    let folder = if folder.contains('\'') {
        serde_json::json!(folder).to_string()
    } else {
        format!("'{folder}'")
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
        "{gap}\n[[apps]]\nname = \"{}\"\nfolder = {folder}\nport = {}\nhttps_port = {}\n{}",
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
}
