use serde::{Deserialize, Serialize};

use crate::{compose, config::App, service};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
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
    #[serde(default)]
    publishers: Option<Vec<Publisher>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Publisher {
    #[serde(rename = "URL", default)]
    url: String,
    #[serde(default)]
    published_port: u16,
}

pub struct State {
    pub status: Status,
    pub containers: Vec<String>,
    /// The port only answers on this PC, other devices can't use its ip.
    pub local_only: bool,
}

pub async fn status(app: &App) -> Result<State, String> {
    if let Some(name) = &app.windows_service {
        return service::status(name).await;
    }
    let output = compose::output(app, &["ps", "--all", "--format", "json"]).await?;
    parse(&output, app.port).map_err(|e| format!("unexpected docker compose output: {e}"))
}

fn parse(output: &str, port: u16) -> serde_json::Result<State> {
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
    let publishers = containers
        .iter()
        .flat_map(|c| c.publishers.iter().flatten());
    let mut hosts = publishers
        .filter(|p| p.published_port == port)
        .map(|p| p.url.as_str())
        .peekable();
    let local_only =
        hosts.peek().is_some() && hosts.all(|host| host.starts_with("127.") || host == "::1");
    Ok(State {
        status,
        local_only,
        containers: containers.into_iter().map(|c| c.name).collect(),
    })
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
            assert_eq!(parse(&output, 1).unwrap().status, expected, "{output}");
        }
        assert!(parse("no json", 1).is_err());
    }

    #[test]
    fn knows_ports_that_stay_on_this_pc() {
        let local_only = |hosts: &[&str]| {
            let publishers: Vec<_> = hosts
                .iter()
                .map(|host| format!(r#"{{"URL":"{host}","PublishedPort":3000}}"#))
                .collect();
            let output = format!(
                r#"{{"State":"running","Name":"x","Publishers":[{{"URL":"","PublishedPort":0}},{}]}}"#,
                publishers.join(",")
            );
            parse(&output, 3000).unwrap().local_only
        };
        assert!(local_only(&["127.0.0.1"]));
        assert!(!local_only(&["0.0.0.0", "::"]));
        assert!(!local_only(&["127.0.0.1", "0.0.0.0"]));
        assert!(
            !parse(r#"{"State":"exited","Name":"x","Publishers":null}"#, 3000)
                .unwrap()
                .local_only
        );
    }
}
