// SPDX-License-Identifier: MIT OR Apache-2.0
//! Spawning and supervising one suite run.
//!
//! The child's stdout/stderr stream straight into the run dir's log files —
//! nothing is buffered in memory. The wall-clock cap is enforced by polling;
//! on expiry the child is killed and reaped, and the caller must treat the
//! run as measuring nothing (artifacts may be half-written — the pipeline
//! short-circuits to `InstrumentError(timeout)` before any parser runs).
//!
//! Kill topology (Unix): the tool is spawned as the leader of its own
//! process group, so every kill here is `killpg` and grandchildren (rustc,
//! test binaries under cargo) die with their parent. The tool's pid lands in
//! `<run_dir>/tool.pid` right after spawn so an out-of-process supervisor
//! (the MCP facade's `cancel_run`) can reach the group; the microseconds
//! between spawn and that write are an unavoidable window where a concurrent
//! cancel cannot find the group. Because the tool leaves the terminal's
//! foreground group, Ctrl-C no longer reaches it directly — SIGINT/SIGTERM
//! are forwarded instead: the poll loop notices the signal, kills the group,
//! reaps, and re-raises under the default disposition, so this process dies
//! signal-fashion WITHOUT writing a finished record and the run honestly
//! reads as unfinished, never as a verdict.
//!
//! Windows has no process groups here: the cap kill is a best-effort
//! `taskkill /T /F` tree walk (it needs live parent-pid links) backstopped
//! by `TerminateProcess` on the direct child.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::store::TOOL_PID_FILE;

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

#[cfg(unix)]
mod signals {
    //! SIGINT/SIGTERM forwarding: the handlers only note the signal; the
    //! runner's poll loop does the killing. Installed once per process and
    //! left installed — a signal landing after the run (during the verdict
    //! write) finishes the write instead of losing the record.

    use std::sync::Once;
    use std::sync::atomic::{AtomicI32, Ordering};

    static PENDING: AtomicI32 = AtomicI32::new(0);
    static INSTALL: Once = Once::new();

    extern "C" fn note(sig: libc::c_int) {
        PENDING.store(sig, Ordering::SeqCst);
    }

    pub fn install() {
        INSTALL.call_once(|| unsafe {
            // SAFETY: `note` is async-signal-safe — a single atomic store.
            libc::signal(libc::SIGINT, note as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, note as *const () as libc::sighandler_t);
        });
    }

    pub fn pending() -> Option<i32> {
        match PENDING.load(Ordering::SeqCst) {
            0 => None,
            sig => Some(sig),
        }
    }

    /// Die by `sig` exactly as the default disposition would have.
    pub fn die(sig: i32) -> ! {
        unsafe {
            // SAFETY: restoring the default disposition and re-raising is
            // the documented way to exit signal-fashion.
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
        unreachable!("the re-raised default disposition terminates the process");
    }
}

/// Kill the tool and everything it spawned (best-effort), then reap it.
fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // The tool is its own group leader (`process_group(0)` at spawn), so
        // its pid names the group. Any failure (ESRCH: the group is already
        // gone) falls back to the direct kill; the wait below reaps either
        // way.
        // SAFETY: killpg only sends a signal; the pgid is the child's own
        // group, created fresh at spawn, never this process's.
        let rc = unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
        if rc != 0 {
            let _ = child.kill();
        }
    }
    #[cfg(windows)]
    {
        // Best-effort tree kill: `taskkill /T` walks live parent-pid links,
        // so it must run while the direct child is still alive; the plain
        // kill is the backstop.
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// Run the spec to completion (or the cap), streaming stdio into
/// `<run_dir>/stdout.log` and `<run_dir>/stderr.log`.
pub fn execute(spec: &RunSpec, run_dir: &Path) -> Result<RawResult, RunnerError> {
    execute_with_pid_mirror(spec, run_dir, None)
}

/// Execute while also mirroring the active tool pid into a supervising gate
/// directory. The mirror lets an out-of-process MCP cancellation reach the
/// current gate member without coupling the runner to gate records.
pub fn execute_with_pid_mirror(
    spec: &RunSpec,
    run_dir: &Path,
    pid_mirror: Option<&Path>,
) -> Result<RawResult, RunnerError> {
    let stdout_path = run_dir.join("stdout.log");
    let stdout = File::create(&stdout_path).map_err(|e| RunnerError::Io(stdout_path, e))?;
    let stderr_path = run_dir.join("stderr.log");
    let stderr = File::create(&stderr_path).map_err(|e| RunnerError::Io(stderr_path, e))?;

    let mut command = Command::new(&spec.argv[0]);
    command
        .args(&spec.argv[1..])
        .current_dir(&spec.cwd)
        .envs(&spec.env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(unix)]
    signals::install();

    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|e| RunnerError::Spawn(spec.argv[0].clone(), e))?;

    // Best-effort: only an out-of-process cancel depends on this file; the
    // in-process kills below hold the child handle directly.
    let pid = format!("{}\n", child.id());
    let _ = std::fs::write(run_dir.join(TOOL_PID_FILE), &pid);
    if let Some(path) = pid_mirror {
        let _ = std::fs::write(path, &pid);
    }

    loop {
        if let Some(status) = child.try_wait().map_err(RunnerError::Wait)? {
            return Ok(RawResult {
                tool_exit: status.code(),
                timed_out: false,
                duration_secs: started.elapsed().as_secs_f64(),
            });
        }
        #[cfg(unix)]
        if let Some(sig) = signals::pending() {
            kill_tree(&mut child);
            signals::die(sig);
        }
        if let Some(cap) = spec.timeout
            && started.elapsed() >= cap
        {
            kill_tree(&mut child);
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

    #[test]
    fn tool_pid_lands_in_run_dir() {
        let dir = scratch("tool-pid");
        execute(&spec(&["cargo", "--version"], &dir, None), &dir).unwrap();
        let pid: u32 = std::fs::read_to_string(dir.join(TOOL_PID_FILE))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_ne!(pid, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// True once signal 0 stops reaching the pid. The retry loop absorbs
    /// asynchronous SIGKILL delivery; the zombie check absorbs the missing
    /// reap when PID 1 is not a real init (a signalled grandchild stays
    /// waitable there, and `kill -0` succeeds on a zombie).
    #[cfg(unix)]
    fn pid_dies(pid: &str) -> bool {
        let pid: libc::pid_t = pid.trim().parse().expect("a numeric pid");
        for _ in 0..100 {
            // SAFETY: kill(pid, 0) performs error checking only — it sends
            // no signal — on a pid this test read from the tool's own
            // stdout, never a group or an arbitrary caller-supplied value.
            let reachable = unsafe { libc::kill(pid, 0) } == 0;
            let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    stat.rfind(')')
                        .map(|close| stat[close + 1..].trim_start().starts_with('Z'))
                })
                .unwrap_or(false);
            if !reachable || zombie {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The cap kill takes the whole process group, not just the direct
    /// child. Discrimination proof: under M2's `child.kill()` the sh dies
    /// and its background sleep survives as an orphan — this assertion then
    /// trips.
    #[cfg(unix)]
    #[test]
    fn wall_clock_cap_kills_the_whole_group() {
        let dir = scratch("group-timeout");
        let argv: &[&str] = &["sh", "-c", "sleep 60 & echo $!; wait"];
        let result = execute(&spec(argv, &dir, Some(Duration::from_millis(300))), &dir).unwrap();
        assert!(result.timed_out);
        let bg_pid = std::fs::read_to_string(dir.join("stdout.log"))
            .unwrap()
            .trim()
            .to_string();
        assert!(!bg_pid.is_empty(), "the shell never printed its child pid");
        assert!(
            pid_dies(&bg_pid),
            "background pid {bg_pid} survived the group kill"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
