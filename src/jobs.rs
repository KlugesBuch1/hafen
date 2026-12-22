use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    time::timeout,
};

use crate::command::command;

pub type Step = Vec<String>;

pub fn step(args: &[&str]) -> Step {
    args.iter().map(|arg| arg.to_string()).collect()
}

/// The last action of an app. Only one can run at a time.
#[derive(Default)]
pub struct Job(Mutex<State>);

#[derive(Clone, Default)]
pub struct State {
    pub action: String,
    pub running: bool,
    pub error: Option<String>,
    pub lines: Vec<String>,
}

impl Job {
    /// Claims the app for an action, false if something else is still running.
    pub fn begin(&self, action: &str) -> bool {
        let mut state = self.lock();
        if state.running {
            return false;
        }
        *state = State {
            action: action.into(),
            running: true,
            ..State::default()
        };
        true
    }

    /// Runs the steps in order and ends the action.
    pub async fn run(&self, folder: PathBuf, steps: Vec<Step>) {
        let result = self.run_steps(&folder, steps).await;
        self.finish(result);
    }

    /// Stops at the first step that fails.
    pub async fn run_steps(&self, folder: &PathBuf, steps: Vec<Step>) -> Result<(), String> {
        for step in steps {
            self.run_step(folder, &step).await?;
        }
        Ok(())
    }

    async fn run_step(&self, folder: &PathBuf, step: &Step) -> Result<(), String> {
        let line = step.join(" ");
        self.push(format!("> {line}"));
        let mut child = command(&step[0])
            .args(&step[1..])
            .current_dir(folder)
            // a login prompt nobody sees would block the app forever
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("can't run {line}: {e}"))?;
        let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let done = async { tokio::join!(self.read(stdout), self.read(stderr), child.wait()).2 };
        // tailscale waits until https is enabled for the tailnet, a build may take as long as it wants
        let limit = if step[0] == "tailscale" {
            Duration::from_secs(120)
        } else {
            Duration::MAX
        };
        let status = timeout(limit, done)
            .await
            .map_err(|_| format!("{line} took too long"))?;
        let status = status.map_err(|e| format!("{line}: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{line} failed ({status})"))
        }
    }

    async fn read(&self, pipe: impl AsyncRead + Unpin) {
        let mut pipe = BufReader::new(pipe);
        let mut line = Vec::new();
        while pipe.read_until(b'\n', &mut line).await.is_ok_and(|n| n > 0) {
            let text = String::from_utf8_lossy(&line);
            // progress bars redraw one line with \r, only the last state matters
            self.push(
                text.trim_end()
                    .rsplit('\r')
                    .next()
                    .unwrap_or_default()
                    .into(),
            );
            line.clear();
        }
    }

    fn push(&self, line: String) {
        self.lock().lines.push(line);
    }

    pub fn finish(&self, result: Result<(), String>) {
        let mut state = self.lock();
        state.running = false;
        state.error = result.err();
    }

    pub fn state(&self) -> State {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_action_at_a_time() {
        let job = Job::default();
        assert!(job.begin("start"));
        assert!(!job.begin("stop"));
        job.run(".".into(), vec![step(&["git", "--version"])]).await;
        assert_eq!(job.state().error, None);
        assert!(job.begin("stop"));
    }

    #[tokio::test]
    async fn stops_at_the_first_failing_step() {
        let job = Job::default();
        job.begin("update");
        let steps = vec![
            step(&["git", "--version"]),
            step(&["git", "nonsense"]),
            step(&["git", "--exec-path"]),
        ];
        job.run(".".into(), steps).await;
        let state = job.state();
        assert!(!state.running);
        assert!(state.error.unwrap().starts_with("git nonsense failed"));
        assert!(
            state
                .lines
                .iter()
                .any(|line| line.starts_with("git version"))
        );
        assert!(
            state
                .lines
                .iter()
                .any(|line| line.contains("not a git command"))
        );
        assert!(!state.lines.contains(&"> git --exec-path".to_string()));
    }
}
