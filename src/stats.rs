use std::{collections::HashMap, path::Path};

use serde::{Deserialize, Serialize};

use crate::command::capture;

#[derive(Debug, Serialize)]
pub struct Stats {
    /// Memory docker can use, on Windows that is the size of its virtual machine.
    total: u64,
    used: u64,
    containers: HashMap<String, Usage>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Usage {
    /// In percent of one core, like docker shows it.
    cpu: f64,
    memory: u64,
}

pub async fn stats() -> Result<Stats, String> {
    let folder = Path::new(".");
    let (stats, total) = tokio::join!(
        capture(
            folder,
            "docker",
            &["stats", "--no-stream", "--format", "json"]
        ),
        capture(folder, "docker", &["info", "--format", "{{.MemTotal}}"]),
    );
    let (stats, total) = (stats?, total?);
    let containers = parse(&stats).map_err(|e| format!("unexpected docker stats output: {e}"))?;
    let used = containers.values().map(|usage| usage.memory).sum();
    Ok(Stats {
        total: total.trim().parse().unwrap_or(0),
        used,
        containers,
    })
}

fn parse(output: &str) -> serde_json::Result<HashMap<String, Usage>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Line {
        name: String,
        #[serde(rename = "CPUPerc")]
        cpu: String,
        mem_usage: String,
    }
    let lines = serde_json::Deserializer::from_str(output).into_iter::<Line>();
    lines
        .map(|line| {
            let line = line?;
            // a container that just stopped shows "--"
            let cpu = line.cpu.trim_end_matches('%').parse().unwrap_or(0.0);
            let memory =
                bytes(line.mem_usage.split('/').next().unwrap_or_default().trim()).unwrap_or(0);
            Ok((line.name, Usage { cpu, memory }))
        })
        .collect()
}

fn bytes(size: &str) -> Option<u64> {
    let (number, unit) = size.split_at(size.find(|c: char| c.is_ascii_alphabetic())?);
    let power = ["B", "KiB", "MiB", "GiB", "TiB"]
        .iter()
        .position(|name| *name == unit)?;
    Some((number.trim().parse::<f64>().ok()? * 1024f64.powi(power as i32)) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_docker_stats() {
        let output = r#"{"CPUPerc":"103.50%","MemUsage":"1.5GiB / 7.6GiB","Name":"db","PIDs":"3"}
            {"CPUPerc":"0.02%","MemUsage":"512KiB / 7.6GiB","Name":"web"}
            {"CPUPerc":"--","MemUsage":"-- / --","Name":"gone"}"#;
        let stats = parse(output).unwrap();
        assert_eq!(
            stats["db"],
            Usage {
                cpu: 103.5,
                memory: 1536 * 1024 * 1024
            }
        );
        assert_eq!(
            stats["web"],
            Usage {
                cpu: 0.02,
                memory: 512 * 1024
            }
        );
        assert_eq!(
            stats["gone"],
            Usage {
                cpu: 0.0,
                memory: 0
            }
        );
        assert!(parse("").unwrap().is_empty());
        assert_eq!(bytes("0B"), Some(0));
    }
}
