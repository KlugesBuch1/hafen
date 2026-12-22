use std::{path::Path, process::Stdio, time::Duration};

use tokio::{process::Command, time::timeout};

/// Runs a quick command and returns its stdout, or what it complained about.
pub async fn capture(folder: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(Duration::from_secs(20), output)
        .await
        .map_err(|_| format!("{program} did not answer within 20 seconds"))?
        .map_err(|e| format!("can't run {program} in {}: {e}", folder.display()))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(format!("{program}: {}", error.trim()))
}
