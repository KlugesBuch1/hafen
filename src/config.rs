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
}

pub const DEFAULT_PORT: u16 = 4700;

fn default_port() -> u16 {
    DEFAULT_PORT
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut config = Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let base = path.parent().unwrap_or(Path::new(""));
        for app in &mut config.apps {
            app.folder = base.join(&app.folder);
        }
        Ok(config)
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
}
