use std::{
    collections::{BTreeMap, HashSet},
    net::TcpListener,
    path::Path,
};

use serde_json::Value;

use crate::{command::capture, config::Config, tailscale};

pub const FIRST_LOCAL: u16 = 3000;
pub const FIRST_HTTPS: u16 = 8443;

/// Ports that are taken and by whom.
pub struct Used {
    by: BTreeMap<u16, String>,
    /// Ports the app's own running containers hold already.
    own: HashSet<u16>,
    can_bind: fn(u16) -> bool,
}

impl Used {
    /// `project` is the compose project of the app that gets a port, its own containers don't count.
    /// A Windows service has none and does not need Docker to run.
    pub async fn collect(config: &Config, project: Option<&str>) -> Result<Self, String> {
        let (containers, serve, listening) =
            tokio::join!(containers(), tailscale::serve(), listening());
        let mut used = Self {
            by: BTreeMap::new(),
            own: HashSet::new(),
            can_bind,
        };
        for port in serve?.ports() {
            used.add(port, "tailscale serve");
        }
        match project {
            Some(project) => used.add_containers(&containers?, project)?,
            None => used.add_containers(&containers.unwrap_or_default(), "")?,
        }
        for port in listening? {
            if !used.own.contains(&port) {
                used.add(port, "another program");
            }
        }
        used.add(config.port, "Hafen itself");
        for app in &config.apps {
            used.add(app.port, &format!("{} in hafen.toml", app.name));
            used.add(app.https_port, &format!("{} in hafen.toml", app.name));
        }
        Ok(used)
    }

    /// The last one who claims a port is named, so the most helpful source comes last.
    pub fn add(&mut self, port: u16, who: &str) {
        self.by.insert(port, who.into());
    }

    fn add_containers(&mut self, inspected: &str, project: &str) -> Result<(), String> {
        let values = serde_json::Deserializer::from_str(inspected)
            .into_iter::<(String, bool, Value, Value)>();
        for container in values {
            let (name, running, labels, bindings) =
                container.map_err(|e| format!("unexpected docker inspect output: {e}"))?;
            let is_own = labels["com.docker.compose.project"] == project;
            let bindings = bindings
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(target, _)| !target.ends_with("/udp"));
            for host in bindings.flat_map(|(_, hosts)| hosts.as_array().into_iter().flatten()) {
                for port in range(host["HostPort"].as_str().unwrap_or_default()) {
                    match (is_own, running) {
                        (false, _) => self.add(
                            port,
                            &format!("the container {}", name.trim_start_matches('/')),
                        ),
                        (true, true) => _ = self.own.insert(port),
                        (true, false) => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Who blocks a local port of the app, None if it is free.
    pub fn local(&self, port: u16) -> Option<&str> {
        let who = self.by.get(&port).map(String::as_str);
        who.or_else(|| (!self.own.contains(&port) && !(self.can_bind)(port)).then_some("Windows"))
    }

    /// The same for its https port, where its own containers are in the way too.
    pub fn https(&self, port: u16) -> Option<&str> {
        self.local(port)
            .or_else(|| self.own.contains(&port).then_some("the app itself"))
    }
}

/// The first port from `start` on that nobody blocks.
pub fn first_free<'a>(start: u16, blocked: impl Fn(u16) -> Option<&'a str>) -> Result<u16, String> {
    (start..=u16::MAX)
        .find(|port| blocked(*port).is_none())
        .ok_or("there is no free port left".into())
}

fn range(ports: &str) -> std::ops::RangeInclusive<u16> {
    let (first, last) = ports.split_once('-').unwrap_or((ports, ports));
    match (first.parse(), last.parse()) {
        (Ok(first), Ok(last)) if first > 0 => first..=last,
        #[allow(clippy::reversed_empty_ranges)]
        _ => 1..=0,
    }
}

/// Windows reserves whole ranges for Hyper-V that no program listens on, only binding shows them.
/// Loopback is enough for that and does not bring up the firewall.
fn can_bind(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

async fn containers() -> Result<String, String> {
    let folder = Path::new(".");
    let mut result = Ok(String::new());
    // a container can disappear between the two commands
    for _ in 0..3 {
        let ids = capture(folder, "docker", &["ps", "--all", "--quiet"]).await?;
        if ids.trim().is_empty() {
            return Ok(String::new());
        }
        // stopped containers show no ports in docker ps
        let format = "[{{json .Name}},{{.State.Running}},{{json .Config.Labels}},{{json .HostConfig.PortBindings}}]";
        let args = ["container", "inspect", "--format", format];
        result = capture(
            folder,
            "docker",
            &args
                .into_iter()
                .chain(ids.split_whitespace())
                .collect::<Vec<_>>(),
        )
        .await;
        if result.is_ok() {
            break;
        }
    }
    result
}

async fn listening() -> Result<Vec<u16>, String> {
    Ok(parse_netstat(
        &capture(Path::new("."), "netstat", &["-an"]).await?,
    ))
}

fn parse_netstat(output: &str) -> Vec<u16> {
    // the state is translated on a german windows, but only listening sockets have port 0 on the other end
    let port = |line: &str| {
        let mut columns = line.split_whitespace();
        let is_tcp = columns.next()?.starts_with("TCP");
        let (local, remote) = (columns.next()?, columns.next()?);
        (is_tcp && remote.ends_with(":0")).then(|| local.rsplit(':').next()?.parse().ok())?
    };
    output.lines().filter_map(port).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used() -> Used {
        // 3004 and 8445 are reserved by windows
        let mut used = Used {
            by: BTreeMap::new(),
            own: HashSet::new(),
            can_bind: |port| ![3000, 3004, 8445].contains(&port),
        };
        let containers = r#"["/old",false,{"com.docker.compose.project":"old"},{"80/tcp":[{"HostIp":"","HostPort":"3001"}]}]
            ["/range",true,null,{"1/tcp":[{"HostPort":"3002-3003"}],"53/udp":[{"HostPort":"3005"}],"2/tcp":[{"HostPort":""}]}]
            ["/app-web-1",true,{"com.docker.compose.project":"app"},{"80/tcp":[{"HostPort":"3000"}],"443/tcp":[{"HostPort":"8443"}]}]
            ["/app-old-1",false,{"com.docker.compose.project":"app"},{"80/tcp":[{"HostPort":"3006"}]}]
            ["/none",true,{},null]"#;
        used.add_containers(containers, "app").unwrap();
        used.add(8444, "tailscale serve");
        used
    }

    #[test]
    fn names_who_blocks_a_port() {
        let used = used();
        assert_eq!(used.local(3001), Some("the container old"));
        assert_eq!(used.local(3003), Some("the container range"));
        assert_eq!(used.local(3004), Some("Windows"));
        assert_eq!(used.local(8444), Some("tailscale serve"));
        for free in [3000, 3005, 3006, 8443] {
            assert_eq!(used.local(free), None, "{free}");
        }
        assert_eq!(used.https(8443), Some("the app itself"));
    }

    #[test]
    fn picks_the_first_free_port() {
        let used = used();
        assert_eq!(first_free(3000, |port| used.local(port)), Ok(3000));
        assert_eq!(first_free(3001, |port| used.local(port)), Ok(3005));
        assert_eq!(first_free(FIRST_HTTPS, |port| used.https(port)), Ok(8446));
        assert!(first_free(65000, |_| Some("x")).is_err());
    }

    #[test]
    fn reads_netstat_in_any_language() {
        let output = "\r\nAktive Verbindungen\r\n\r\n  Proto  Lokale Adresse         Remoteadresse          Status\r\n\
            \x20 TCP    0.0.0.0:135            0.0.0.0:0              ABHÖREN\r\n\
            \x20 TCP    127.0.0.1:4700         0.0.0.0:0              LISTENING\r\n\
            \x20 TCP    192.168.1.5:50123      1.2.3.4:443            HERGESTELLT\r\n\
            \x20 TCP    [::1]:3000             [::]:0                 ABHÖREN\r\n\
            \x20 UDP    0.0.0.0:5353           *:*\r\n";
        assert_eq!(parse_netstat(output), [135, 4700, 3000]);
    }
}
