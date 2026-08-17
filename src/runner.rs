// SPDX-License-Identifier: MIT OR Apache-2.0
//! Spawning and supervising one suite run.
//!
//! The child's stdout/stderr stream straight into the run dir's log files —
//! nothing is buffered in memory. The wall-clock cap is enforced by polling;
//! on expiry the child is killed and reaped, and the caller must treat the
//! run as measuring nothing (artifacts may be half-written — the pipeline
//! short-circuits to `InstrumentError(timeout)` before any parser runs).
//!
//! `Child::kill` terminates only the direct child on both Unix (SIGKILL) and
//! Windows (TerminateProcess); grandchildren (rustc, test binaries under
//! cargo) may be orphaned. Process-group semantics arrive with M3's
//! `cancel_run`.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum RunnerError {
    #[error("cannot create `{0}`: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("cannot spawn `{0}`: {1}")]
    Spawn(String, std::io::Error),
    #[error("waiting on the child failed: {0}")]
    Wait(std::io::Error),
}

/// Everything needed to spawn one run: the templated argv, an absolute
/// working directory, env overrides merged over the inherited environment,
/// and the optional wall-clock cap.
pub struct RunSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
}

/// What actually happened at the process level, before any parsing.
#[derive(Debug)]
pub struct RawResult {
    /// The tool's exit code; `None` when killed by a signal or by the cap.
    pub tool_exit: Option<i32>,
    /// The wall-clock cap elapsed and the child was killed.
    pub timed_out: bool,
    pub duration_secs: f64,
}

const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Run the spec to completion (or the cap), streaming stdio into
/// `<run_dir>/stdout.log` and `<run_dir>/stderr.log`.
pub fn execute(spec: &RunSpec, run_dir: &Path) -> Result<RawResult, RunnerError> {
    let stdout_path = run_dir.join("stdout.log");
    let stdout = File::create(&stdout_path).map_err(|e| RunnerError::Io(stdout_path, e))?;
    let stderr_path = run_dir.join("stderr.log");
    let stderr = File::create(&stderr_path).map_err(|e| RunnerError::Io(stderr_path, e))?;

    let started = Instant::now();
    let mut child = Command::new(&spec.argv[0])
        .args(&spec.argv[1..])
        .current_dir(&spec.cwd)
        .envs(&spec.env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|e| RunnerError::Spawn(spec.argv[0].clone(), e))?;

    loop {
        if let Some(status) = child.try_wait().map_err(RunnerError::Wait)? {
            return Ok(RawResult {
                tool_exit: status.code(),
                timed_out: false,
                duration_secs: started.elapsed().as_secs_f64(),
            });
        }
        if let Some(cap) = spec.timeout
            && started.elapsed() >= cap
        {
            // The child may exit between try_wait and kill; that race makes
            // kill fail, and the wait below still reaps either way.
            let _ = child.kill();
            let _ = child.wait();
            return Ok(RawResult {
                tool_exit: None,
                timed_out: true,
                duration_secs: started.elapsed().as_secs_f64(),
            });
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("panoptest-runner-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spec(argv: &[&str], dir: &Path, timeout: Option<Duration>) -> RunSpec {
        RunSpec {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: dir.to_path_buf(),
            env: BTreeMap::new(),
            timeout,
        }
    }

    #[test]
    fn stdio_streams_to_log_files() {
        let dir = scratch("stdio");
        let result = execute(&spec(&["cargo", "--version"], &dir, None), &dir).unwrap();
        assert_eq!(result.tool_exit, Some(0));
        assert!(!result.timed_out);
        let stdout = std::fs::read_to_string(dir.join("stdout.log")).unwrap();
        assert!(stdout.contains("cargo"), "{stdout}");
        assert!(dir.join("stderr.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_program_is_a_spawn_error() {
        let dir = scratch("spawn-fail");
        let err = execute(&spec(&["panoptest-no-such-tool"], &dir, None), &dir).unwrap_err();
        assert!(matches!(err, RunnerError::Spawn(_, _)), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wall_clock_cap_kills_and_reaps() {
        let dir = scratch("timeout");
        #[cfg(unix)]
        let sleeper: &[&str] = &["sleep", "60"];
        #[cfg(windows)]
        let sleeper: &[&str] = &["ping", "-n", "60", "127.0.0.1"];
        let result = execute(&spec(sleeper, &dir, Some(Duration::from_millis(300))), &dir).unwrap();
        assert!(result.timed_out);
        assert_eq!(result.tool_exit, None);
        assert!(
            result.duration_secs < 30.0,
            "kill did not take: {}s",
            result.duration_secs
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
