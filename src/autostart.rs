use std::{env, path::Path};

use crate::command::capture;

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub async fn is_enabled() -> bool {
    reg(&["query", RUN_KEY, "/v", "Hafen"]).await.is_ok()
}

pub async fn set(enabled: bool, config: &Path) -> Result<(), String> {
    if !enabled {
        return reg(&["delete", RUN_KEY, "/v", "Hafen", "/f"]).await;
    }
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let command = format!("\"{}\" --hidden \"{}\"", exe.display(), config.display());
    reg(&[
        "add", RUN_KEY, "/v", "Hafen", "/t", "REG_SZ", "/d", &command, "/f",
    ])
    .await
}

async fn reg(args: &[&str]) -> Result<(), String> {
    capture(Path::new("."), "reg", args).await.map(|_| ())
}
