use serde::{Deserialize, Serialize};

use crate::{compose, config::App};

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Stopped,
    Unhealthy,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    name: String,
    state: String,
    #[serde(default)]
    health: String,
    #[serde(default)]
    exit_code: i32,
}

/// State of an app and the names of its containers.
pub async fn status(app: &App) -> Result<(Status, Vec<String>), String> {
    let output = compose::output(app, &["ps", "--all", "--format", "json"]).await?;
    parse(&output).map_err(|e| format!("unexpected docker compose output: {e}"))
}

fn parse(output: &str) -> serde_json::Result<(Status, Vec<String>)> {
    // compose prints one object per line since 2.21 and an array before that
    let containers: Vec<Container> = if output.trim_start().starts_with('[') {
        serde_json::from_str(output)?
    } else {
        serde_json::Deserializer::from_str(output)
            .into_iter()
            .collect::<Result<_, _>>()?
    };
    let running = containers.iter().any(|c| c.state == "running");
    let broken = containers.iter().any(|c| match c.state.as_str() {
        "running" => c.health == "unhealthy",
        "restarting" | "dead" => true,
        "exited" => running && c.exit_code != 0,
        _ => false,
    });
    let status = match (broken, running) {
        (true, _) => Status::Unhealthy,
        (false, true) => Status::Running,
        (false, false) => Status::Stopped,
    };
    Ok((status, containers.into_iter().map(|c| c.name).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(state: &str, health: &str, exit_code: i32) -> String {
        format!(r#"{{"State":"{state}","Health":"{health}","ExitCode":{exit_code},"Name":"x"}}"#)
    }

    #[test]
    fn reads_container_states() {
        let ok = container("running", "healthy", 0);
        let sick = container("running", "unhealthy", 0);
        let crashed = container("exited", "", 1);
        let done = container("exited", "", 0);
        for (output, expected) in [
            (String::new(), Status::Stopped),
            (ok.clone(), Status::Running),
            (container("running", "", 0), Status::Running),
            (container("running", "starting", 0), Status::Running),
            (crashed.clone(), Status::Stopped),
            (container("restarting", "", 1), Status::Unhealthy),
            (format!("{ok}\n{sick}\n"), Status::Unhealthy),
            (format!("{ok}\n{crashed}\n"), Status::Unhealthy),
            (format!("{ok}\n{done}\n"), Status::Running),
            (format!("[{ok},{sick}]"), Status::Unhealthy),
            ("[]".into(), Status::Stopped),
        ] {
            assert_eq!(parse(&output).unwrap().0, expected, "{output}");
        }
        assert!(parse("no json").is_err());
    }
}
