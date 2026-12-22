use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Mutex, MutexGuard},
};

use tokio::process::Command;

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
            error: None,
        };
        true
    }

    /// Runs the steps in order and stops at the first one that fails.
    pub async fn run(&self, folder: PathBuf, steps: Vec<Step>) {
        let mut result = Ok(());
        for step in steps {
            result = run_step(&folder, &step).await;
            if result.is_err() {
                break;
            }
        }
        self.finish(result);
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

async fn run_step(folder: &PathBuf, step: &Step) -> Result<(), String> {
    let line = step.join(" ");
    let output = Command::new(&step[0])
        .args(&step[1..])
        .current_dir(folder)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("can't run {line}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "{line} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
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
}
