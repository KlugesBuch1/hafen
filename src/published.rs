use std::{collections::BTreeMap, fs, path::Path};

use serde::Serialize;
use serde_json::{Value, json};

use crate::{command::capture, compose, config::App, envfile};

/// The ports an app's compose files publish, with variables filled in and as written.
pub struct Ports {
    pub project: String,
    resolved: Value,
    raw: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Published {
    pub service: String,
    /// Port inside the container.
    pub target: u16,
    /// Port on this PC, None if docker picks a random one.
    pub port: Option<u16>,
    #[serde(skip)]
    index: usize,
}

/// What was done to give an app its port.
#[derive(Debug, PartialEq)]
pub enum Change {
    Nothing,
    /// The variable and the .env from before.
    Env(String, Option<String>),
    Override,
}

impl Ports {
    pub async fn read(app: &App) -> Result<Self, String> {
        let (resolved, raw) = tokio::join!(
            compose::output(app, &["config", "--format", "json"]),
            compose::output(app, &["config", "--no-interpolate", "--format", "json"]),
        );
        Self::parse(&resolved?, &raw?).map_err(|e| format!("unexpected docker compose output: {e}"))
    }

    fn parse(resolved: &str, raw: &str) -> serde_json::Result<Self> {
        let (mut resolved, mut raw): (Value, Value) =
            (serde_json::from_str(resolved)?, serde_json::from_str(raw)?);
        let project = resolved["name"].as_str().unwrap_or_default().into();
        Ok(Self {
            project,
            resolved: resolved["services"].take(),
            raw: raw["services"].take(),
        })
    }

    /// All published tcp ports.
    pub fn list(&self) -> Vec<Published> {
        let services = self.resolved.as_object().into_iter().flatten();
        let ports = services.flat_map(|(name, service)| {
            service["ports"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(move |entry| (name, entry))
        });
        ports
            .filter(|(_, (_, port))| port["protocol"] != "udp")
            .filter_map(|(service, (index, port))| {
                Some(Published {
                    service: service.clone(),
                    target: port["target"].as_u64()?.try_into().ok()?,
                    port: port["published"]
                        .as_str()
                        .and_then(|port| port.parse().ok()),
                    index,
                })
            })
            .collect()
    }

    /// The entries of a service as written, None if ranges make them differ from the resolved ones.
    fn raw_entries(&self, service: &str) -> Option<&Vec<Value>> {
        let raw = self.raw[service]["ports"].as_array()?;
        (raw.len() == self.resolved[service]["ports"].as_array()?.len()).then_some(raw)
    }

    /// The variable that alone decides the port on this PC, as in "${WEB_PORT:-3000}:8080".
    fn variable(&self, published: &Published) -> Option<&str> {
        let port = match self.raw_entries(&published.service)?.get(published.index)? {
            Value::String(port) => {
                let mut parts = split_ports(port);
                parts.pop();
                parts.pop()?
            }
            port => port["published"].as_str()?,
        };
        variable_name(port)
    }

    /// Replaces the ports of the service, without !override compose would add the new one to the old.
    fn override_file(&self, published: &Published, port: u16) -> String {
        let resolved = self.resolved[&published.service]["ports"].as_array();
        let mut entries = self
            .raw_entries(&published.service)
            .or(resolved)
            .cloned()
            .unwrap_or_default();
        if let (Some(entry), Some(old)) = (
            entries.get_mut(published.index),
            resolved.and_then(|ports| ports.get(published.index)),
        ) {
            *entry = old.clone();
            entry["published"] = json!(port.to_string());
        }
        // json is valid yaml
        let entries: String = entries
            .iter()
            .map(|entry| format!("      - {entry}\n"))
            .collect();
        format!(
            "# written by hafen, sets the port of this app\nservices:\n  {}:\n    ports: !override\n{entries}",
            json!(published.service)
        )
    }
}

/// Splits "ip:published:target" but not inside of ${} or [].
fn split_ports(entry: &str) -> Vec<&str> {
    let mut depth = 0;
    let is_separator = move |c: char| {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            _ => {}
        }
        c == ':' && depth == 0
    };
    entry.split(is_separator).collect()
}

fn variable_name(text: &str) -> Option<&str> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let text = text.strip_prefix('$')?;
    let (name, rest) = match text
        .strip_prefix('{')
        .and_then(|text| text.strip_suffix('}'))
    {
        Some(inner) => inner.split_at(inner.find(|c| !is_name(c)).unwrap_or(inner.len())),
        None => (text, ""),
    };
    // ${NAME:+x} and the like don't pass the value on
    let passes_value = ["", ":-", "-", ":?", "?"].iter().any(|op| {
        if op.is_empty() {
            rest.is_empty()
        } else {
            rest.starts_with(op)
        }
    });
    (passes_value && !name.is_empty() && name.chars().all(is_name)).then_some(name)
}

/// Gives an app its port without touching files that git pull has to update.
pub async fn set_port(
    app: &mut App,
    ports: &Ports,
    published: &Published,
    port: u16,
    base: &Path,
) -> Result<Change, String> {
    if published.port == Some(port) {
        return Ok(Change::Nothing);
    }
    if let Some(name) = ports.variable(published)
        && !env_in_git(app).await
    {
        let old = envfile::read(&app.folder)?;
        let changes = BTreeMap::from([(name.to_string(), port.to_string())]);
        envfile::save(&app.folder, &base.join("backups").join(&app.name), &changes)?;
        let change = Change::Env(name.into(), old);
        if is_set(app, published, port).await {
            return Ok(change);
        }
        // a variable of windows itself wins over .env for example
        undo(app, &change)?;
    }
    let folder = base.join("overrides");
    let files = (1..).map(|n| {
        folder.join(if n == 1 {
            format!("{}.yaml", app.name)
        } else {
            format!("{}-{n}.yaml", app.name)
        })
    });
    let file = files.into_iter().find(|file| !file.exists()).unwrap();
    fs::create_dir_all(&folder)
        .and_then(|_| fs::write(&file, ports.override_file(published, port)))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    app.override_file = Some(file);
    if !is_set(app, published, port).await {
        undo(app, &Change::Override)?;
        return Err(format!(
            "the port can't be changed to {port}, docker compose 2.24.4 or newer is needed for that"
        ));
    }
    Ok(Change::Override)
}

/// Takes back what set_port did.
pub fn undo(app: &mut App, change: &Change) -> Result<(), String> {
    let result = match change {
        Change::Nothing => Ok(()),
        Change::Env(_, Some(old)) => fs::write(app.folder.join(".env"), old),
        Change::Env(_, None) => fs::remove_file(app.folder.join(".env")),
        Change::Override => app.override_file.take().map_or(Ok(()), fs::remove_file),
    };
    result.map_err(|e| format!("can't undo the port change: {e}"))
}

async fn is_set(app: &App, published: &Published, port: u16) -> bool {
    let Ok(ports) = Ports::read(app).await else {
        return false;
    };
    let mut now = ports
        .list()
        .into_iter()
        .filter(|now| now.port == Some(port));
    now.next()
        .is_some_and(|now| now.service == published.service && now.index == published.index)
        && now.next().is_none()
}

async fn env_in_git(app: &App) -> bool {
    let tracked = capture(&app.folder, "git", &["ls-files", ".env"]).await;
    tracked.is_ok_and(|files| !files.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports() -> Ports {
        let resolved = r#"{"name":"app","services":{
            "db":{"ports":[{"target":5432,"published":"5432","protocol":"tcp"},{"target":53,"published":"53","protocol":"udp"}]},
            "range":{"ports":[{"target":1,"published":"6001","protocol":"tcp"},{"target":2,"published":"6002","protocol":"tcp"}]},
            "web":{"ports":[{"target":8080,"published":"3000","protocol":"tcp","host_ip":"127.0.0.1"},{"target":9000,"protocol":"tcp"}]},
            "worker":{}}}"#;
        let raw = r#"{"services":{
            "db":{"ports":["5432:5432","53:53/udp"]},
            "range":{"ports":["6001-6002:1-2"]},
            "web":{"ports":["127.0.0.1:${WEB_PORT:-3000}:8080","9000"]},
            "worker":{}}}"#;
        Ports::parse(resolved, raw).unwrap()
    }

    #[test]
    fn lists_tcp_ports() {
        let list: Vec<_> = ports()
            .list()
            .into_iter()
            .map(|p| (p.service, p.target, p.port))
            .collect();
        let expected = [
            ("db", 5432, Some(5432)),
            ("range", 1, Some(6001)),
            ("range", 2, Some(6002)),
            ("web", 8080, Some(3000)),
            ("web", 9000, None),
        ];
        assert_eq!(
            list,
            expected.map(|(service, target, port)| (service.to_string(), target, port))
        );
    }

    #[test]
    fn finds_the_variable() {
        let ports = ports();
        let names: Vec<_> = ports
            .list()
            .iter()
            .map(|published| ports.variable(published))
            .collect();
        assert_eq!(names, [None, None, None, Some("WEB_PORT"), None]);
        for (text, name) in [
            ("$PORT", Some("PORT")),
            ("${PORT}", Some("PORT")),
            ("${PORT:?set it}", Some("PORT")),
            ("${PORT-${OTHER:-1}}", Some("PORT")),
            ("${PORT:+1}", None),
            ("3${PORT}", None),
            ("$PORT-$END", None),
            ("3000", None),
        ] {
            assert_eq!(variable_name(text), name, "{text}");
        }
    }

    #[test]
    fn override_keeps_the_other_ports() {
        let ports = ports();
        let text = ports.override_file(&ports.list()[3], 3001);
        assert!(text.contains("  \"web\":\n    ports: !override\n"));
        assert!(
            text.contains(r#""published":"3001""#) && text.contains(r#""host_ip":"127.0.0.1""#)
        );
        assert!(text.contains("      - \"9000\"\n") && !text.contains("3000"));
        let text = ports.override_file(&ports.list()[1], 7001);
        assert!(text.contains(r#""published":"7001""#) && text.contains(r#""published":"6002""#));
    }
}
