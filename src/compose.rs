use std::path::Path;

use crate::{command::capture, config::App, envfile, jobs::Step};

/// The names docker compose looks for, in its order.
const FILES: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yml",
    "docker-compose.yaml",
];
const OVERRIDES: [&str; 4] = [
    "compose.override.yml",
    "compose.override.yaml",
    "docker-compose.override.yml",
    "docker-compose.override.yaml",
];

pub fn has_file(folder: &Path) -> bool {
    let files = files(folder);
    !files.is_empty() && files.iter().all(|file| folder.join(file).is_file())
}

fn first(folder: &Path, names: [&str; 4]) -> Option<String> {
    names
        .into_iter()
        .find(|name| folder.join(name).is_file())
        .map(Into::into)
}

/// A docker compose command for an app, to be run in its folder.
pub fn compose(app: &App, args: &[&str]) -> Step {
    let mut step = vec!["docker".to_string(), "compose".into()];
    if let Some(file) = &app.override_file {
        // with -f compose stops looking for files itself, so all of them have to be named
        let files = files(&app.folder)
            .into_iter()
            .chain([file.display().to_string()]);
        step.extend(files.flat_map(|file| ["-f".into(), file]));
    }
    step.extend(args.iter().map(|arg| arg.to_string()));
    step
}

/// Runs a quick docker compose command and returns its output.
pub async fn output(app: &App, args: &[&str]) -> Result<String, String> {
    let step = compose(app, args);
    let args: Vec<_> = step[1..].iter().map(String::as_str).collect();
    capture(&app.folder, "docker", &args).await
}

fn files(folder: &Path) -> Vec<String> {
    let vars = envfile::read(folder)
        .ok()
        .flatten()
        .and_then(|text| envfile::parse(&text).ok())
        .unwrap_or_default();
    let var = |key: &str| {
        vars.iter()
            .find(|var| var.key == key)
            .map(|var| var.value.as_str())
    };
    if let Some(files) = var("COMPOSE_FILE") {
        let separator =
            var("COMPOSE_PATH_SEPARATOR").unwrap_or(if cfg!(windows) { ";" } else { ":" });
        return files.split(separator).map(Into::into).collect();
    }
    [first(folder, FILES), first(folder, OVERRIDES)]
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn names_all_files_with_an_override() {
        let folder = std::env::temp_dir().join(format!("hafen-compose-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        assert!(!has_file(&folder));
        fs::write(folder.join("docker-compose.yml"), "").unwrap();
        assert!(has_file(&folder));
        let mut app = App {
            name: "x".into(),
            folder: folder.clone(),
            windows_service: None,
            port: 1,
            https_port: 1,
            override_file: None,
        };
        assert_eq!(compose(&app, &["stop"]).join(" "), "docker compose stop");
        app.override_file = Some("x.yaml".into());
        assert_eq!(
            compose(&app, &["stop"]).join(" "),
            "docker compose -f docker-compose.yml -f x.yaml stop"
        );
        fs::write(folder.join("docker-compose.override.yml"), "").unwrap();
        let args =
            "docker compose -f docker-compose.yml -f docker-compose.override.yml -f x.yaml ps";
        assert_eq!(compose(&app, &["ps"]).join(" "), args);
        fs::write(
            folder.join(".env"),
            "COMPOSE_PATH_SEPARATOR=,\nCOMPOSE_FILE=a.yml,b.yml\n",
        )
        .unwrap();
        assert_eq!(
            compose(&app, &["ps"]).join(" "),
            "docker compose -f a.yml -f b.yml -f x.yaml ps"
        );
        fs::remove_dir_all(folder).unwrap();
    }
}
