use std::{env, fs::File, os::windows::process::CommandExt, path::Path, process::Command};

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn enable(config: &Path) -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let command = format!("\"{}\" background \"{}\"", exe.display(), config.display());
    reg(&[
        "add", RUN_KEY, "/v", "Hafen", "/t", "REG_SZ", "/d", &command, "/f",
    ])
}

pub fn disable() -> Result<(), String> {
    reg(&["delete", RUN_KEY, "/v", "Hafen", "/f"])
}

fn reg(args: &[&str]) -> Result<(), String> {
    let status = Command::new("reg")
        .args(args)
        .status()
        .map_err(|e| format!("can't run reg: {e}"))?;
    status.success().then_some(()).ok_or("reg failed".into())
}

/// Starts hafen again without a console window, docker and git then stay hidden too.
pub fn background(config: &Path) -> Result<(), String> {
    let start = || {
        let log = File::create(config.with_file_name("hafen.log"))?;
        Command::new(env::current_exe()?)
            .arg(config)
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    };
    start()
        .map(|_| ())
        .map_err(|e| format!("can't start in the background: {e}"))
}
