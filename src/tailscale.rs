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
    /// Open to the internet through Funnel.
    pub public: bool,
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

fn target(app: &App) -> String {
    format!("http://127.0.0.1:{}", app.port)
}

/// Shares an app on its https port, with the tailnet or through Funnel with the whole internet.
/// Sharing with the tailnet also takes back an earlier Funnel.
pub fn on(app: &App, public: bool) -> Step {
    let program = if public { "funnel" } else { "serve" };
    step(&[
        "tailscale",
        program,
        "--bg",
        "--yes",
        &format!("--https={}", app.https_port),
        &target(app),
    ])
}

/// The tailscale command only checks 443 itself and accepts ports that then don't work.
pub fn check_funnel_port(app: &App) -> Result<(), String> {
    if [443, 8443, 10000].contains(&app.https_port) {
        return Ok(());
    }
    Err(format!(
        "Funnel only works on the ports 443, 8443 and 10000, not on {}. Switch HTTPS off, then change https_port in hafen.toml.",
        app.https_port
    ))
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
            public: false,
            error: Some(format!("https port {port} already serves something else")),
        };
    };
    let public = serve.allow_funnel.get(address) == Some(&true);
    Https {
        url: Some(format!(
            "https://{}",
            address.strip_suffix(":443").unwrap_or(address)
        )),
        public,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(output: &str, port: u16, https_port: u16) -> Https {
        let app = App {
            name: "x".into(),
            folder: ".".into(),
            windows_service: None,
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
        assert!(public.public && public.error.is_none());
        assert!(!check(output, 3000, 443).public);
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

    #[test]
    fn public_only_on_funnel_ports() {
        let app = |https_port| App {
            name: "x".into(),
            folder: ".".into(),
            windows_service: None,
            port: 3000,
            https_port,
            override_file: None,
        };
        assert_eq!(
            on(&app(443), true).join(" "),
            "tailscale funnel --bg --yes --https=443 http://127.0.0.1:3000"
        );
        assert_eq!(
            on(&app(443), false).join(" "),
            "tailscale serve --bg --yes --https=443 http://127.0.0.1:3000"
        );
        assert!(
            [443, 8443, 10000]
                .iter()
                .all(|port| check_funnel_port(&app(*port)).is_ok())
        );
        assert!(check_funnel_port(&app(8444)).is_err());
    }
}
