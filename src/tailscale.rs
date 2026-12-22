use std::{collections::HashMap, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    command::capture,
    config::App,
    jobs::{Step, step},
};

/// The parts of `tailscale serve status --json` that matter here.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Serve {
    #[serde(rename = "TCP")]
    tcp: HashMap<u16, serde::de::IgnoredAny>,
    web: HashMap<String, Web>,
    allow_funnel: HashMap<String, bool>,
    /// Serve commands that run in a terminal instead of the background.
    foreground: HashMap<String, Serve>,
}

impl Serve {
    pub fn ports(&self) -> Vec<u16> {
        self.tcp
            .keys()
            .copied()
            .chain(self.foreground.values().flat_map(Serve::ports))
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Web {
    handlers: HashMap<String, Handler>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Handler {
    proxy: String,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Https {
    pub url: Option<String>,
    pub error: Option<String>,
}

pub async fn serve() -> Result<Serve, String> {
    let output = capture(Path::new("."), "tailscale", &["serve", "status", "--json"]).await?;
    parse(&output).map_err(|e| format!("unexpected tailscale output: {e}"))
}

pub async fn ip() -> Option<String> {
    let output = capture(Path::new("."), "tailscale", &["ip", "-4"])
        .await
        .ok()?;
    output
        .lines()
        .next()
        .map(|ip| ip.trim().to_string())
        .filter(|ip| !ip.is_empty())
}

fn parse(output: &str) -> serde_json::Result<Serve> {
    // it prints null while nothing is served
    Ok(serde_json::from_str::<Option<Serve>>(output)?.unwrap_or_default())
}

pub fn target(app: &App) -> String {
    format!("http://127.0.0.1:{}", app.port)
}

pub fn off(app: &App) -> Step {
    step(&[
        "tailscale",
        "serve",
        &format!("--https={}", app.https_port),
        "off",
    ])
}

pub fn https(serve: &Serve, app: &App) -> Https {
    let port = app.https_port;
    if !serve.tcp.contains_key(&port) {
        return Https::default();
    }
    let web = serve
        .web
        .iter()
        .find(|(address, _)| address.ends_with(&format!(":{port}")));
    let ours = web.filter(|(_, web)| {
        let handler = web.handlers.get("/").filter(|_| web.handlers.len() == 1);
        handler.is_some_and(|handler| handler.proxy.trim_end_matches('/') == target(app))
    });
    let Some((address, _)) = ours else {
        return Https {
            url: None,
            error: Some(format!("https port {port} already serves something else")),
        };
    };
    let public = serve.allow_funnel.get(address) == Some(&true);
    Https {
        url: Some(format!(
            "https://{}",
            address.strip_suffix(":443").unwrap_or(address)
        )),
        error: public.then(|| "Funnel makes this port public, switch HTTPS off to close it".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(output: &str, port: u16, https_port: u16) -> Https {
        let app = App {
            name: "x".into(),
            folder: ".".into(),
            port,
            https_port,
            override_file: None,
        };
        https(&parse(output).unwrap(), &app)
    }

    #[test]
    fn reads_serve_status() {
        let output = r#"{
            "TCP": { "443": { "HTTPS": true }, "8443": { "HTTPS": true }, "22": { "TCPForward": "127.0.0.1:22" } },
            "Web": {
                "pc.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:3000" } } },
                "pc.tail1.ts.net:8443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:3001" } } }
            },
            "AllowFunnel": { "pc.tail1.ts.net:8443": true }
        }"#;
        assert_eq!(
            check(output, 3000, 443).url.unwrap(),
            "https://pc.tail1.ts.net"
        );
        let public = check(output, 3001, 8443);
        assert_eq!(public.url.unwrap(), "https://pc.tail1.ts.net:8443");
        assert!(public.error.unwrap().contains("Funnel"));
        assert_eq!(check(output, 3000, 8444), Https::default());
        for (port, https_port) in [(3000, 8443), (22, 22)] {
            let taken = check(output, port, https_port);
            assert!(taken.url.is_none() && taken.error.is_some());
        }
    }

    #[test]
    fn lists_all_ports() {
        let output =
            r#"{ "TCP": { "443": {} }, "Foreground": { "a1": { "TCP": { "8443": {} } } } }"#;
        assert_eq!(parse(output).unwrap().ports(), [443, 8443]);
    }

    #[test]
    fn nothing_served() {
        assert_eq!(check("null", 3000, 443), Https::default());
        assert_eq!(check("{}", 3000, 443), Https::default());
    }
}
