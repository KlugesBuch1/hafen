use std::path::Path;

use crate::{
    command::capture,
    jobs::{self, Step},
    status::{State, Status},
};

/// Service names end up in a powershell command, so nothing that means something there is allowed.
/// A $ is fine inside of single quotes.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_.$".contains(c))
}

/// Starts, stops or restarts a service. Unlike sc and net, powershell waits until it is done
/// and has no problem with a service that already runs or is stopped.
pub fn step(action: &str, name: &str) -> Step {
    let verb = match action {
        "start" => "Start",
        "stop" => "Stop",
        _ => "Restart",
    };
    let command = format!("{verb}-Service -Name '{name}'");
    jobs::step(&["powershell", "-NoProfile", "-Command", &command])
}

pub async fn status(name: &str) -> Result<State, String> {
    let output = capture(Path::new("."), "sc", &["query", name]).await?;
    Ok(State {
        status: parse(&output),
        containers: Vec::new(),
        local_only: false,
    })
}

fn parse(output: &str) -> Status {
    // the labels are translated, the number and name of the state are not
    let running = output.lines().any(|line| {
        let state = line.split_once(':').map_or("", |(_, state)| state);
        state.split_whitespace().eq(["4", "RUNNING"])
    });
    if running {
        Status::Running
    } else {
        Status::Stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_state_in_any_language() {
        let output = |label: &str, state: &str| {
            format!(
                "\r\nSERVICE_NAME: RUNNING\r\n        TYPE               : 10  WIN32_OWN_PROCESS\r\n        {label}              : {state}\r\n\
                \x20                               (STOPPABLE, PAUSABLE, ACCEPTS_SHUTDOWN)\r\n        WIN32_EXIT_CODE    : 0  (0x0)\r\n"
            )
        };
        assert_eq!(parse(&output("STATE", "4  RUNNING ")), Status::Running);
        assert_eq!(parse(&output("STATUS", "4  RUNNING ")), Status::Running);
        assert_eq!(parse(&output("STATE", "1  STOPPED ")), Status::Stopped);
        assert_eq!(
            parse(&output("STATE", "2  START_PENDING ")),
            Status::Stopped
        );
    }

    #[test]
    fn names_can_not_break_out_of_the_command() {
        for good in ["JellyfinServer", "MSSQL$SQLEXPRESS", "My Service-1.0"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "x'; calc; '", "x\u{2019}", "x\"", "*", "x\ny"] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert_eq!(
            step("restart", "JellyfinServer").join(" "),
            "powershell -NoProfile -Command Restart-Service -Name 'JellyfinServer'"
        );
    }
}
