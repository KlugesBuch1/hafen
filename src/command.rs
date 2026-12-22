use std::{path::Path, process::Stdio, time::Duration};

use tokio::{process::Command, time::timeout};

/// Every command starts hidden, on Windows each one would open a console window.
pub fn command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

/// Runs a quick command and returns its stdout, or what it complained about.
pub async fn capture(folder: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    if !folder.is_dir() {
        return Err(format!("the folder {} does not exist", folder.display()));
    }
    let output = command(program)
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(Duration::from_secs(20), output)
        .await
        .map_err(|_| format!("{program} did not answer within 20 seconds"))?
        .map_err(|e| format!("can't run {program}: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    // sc complains on stdout
    let error = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let error = String::from_utf8_lossy(error);
    Err(format!("{program}: {}", error.trim()))
}
