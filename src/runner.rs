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
    /// The program could not be started. `searched` is the `PATH` the
    /// lookup used, when the program was a bare name: under MCP that is
    /// the environment the *client* launched the server with, which is
    /// often not the agent's own shell — and without it named, a missing
    /// directory is invisible.
    #[error("cannot spawn `{program}`: {error}{}", searched_note(.searched))]
    Spawn {
        program: String,
        error: std::io::Error,
        searched: Option<String>,
    },
    #[error("waiting on the child failed: {0}")]
    Wait(std::io::Error),
}

fn searched_note(searched: &Option<String>) -> String {
    match searched {
        Some(path) => format!(" (searched PATH={path})"),
        None => String::new(),
    }
}

/// The `PATH` a bare program name is looked up in: the suite's own `PATH`
/// override if it sets one (std searches the child's `PATH` then), else
/// this process's. `None` when the name carries a directory, which is not
/// looked up at all.
fn searched_path(program: &str, env: &BTreeMap<String, String>) -> Option<String> {
    if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        return None;
    }
    let path = match env.get("PATH") {
        Some(path) => path.clone(),
        None => std::env::var_os("PATH")
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    Some(path)
}

/// Everything needed to spawn one run: the templated argv, an absolute
/// working directory, env overrides merged over the inherited environment,
/// and the optional wall-clock cap.
pub struct RunSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
    /// Opt-in cap on the bytes the run may write into its run directory;
    /// `None` = no cap. Enforced by sampling, so a run can overshoot by
    /// whatever it writes in one [`BUDGET_SAMPLE_INTERVAL`].
    pub artifact_budget: Option<u64>,
}

/// What actually happened at the process level, before any parsing.
#[derive(Debug)]
pub struct RawResult {
    /// The tool's exit code; `None` when killed by a signal or by the cap.
    pub tool_exit: Option<i32>,
    /// The wall-clock cap elapsed and the child was killed.
    pub timed_out: bool,
    /// The run directory outgrew the artifact budget and the child was
    /// killed.
    pub budget_exceeded: bool,
    pub duration_secs: f64,
}

const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How often the run directory is measured against an artifact budget. A
/// walk of a mutation sweep's log tree is thousands of `stat`s, so not on
/// every poll; once a second bounds the overshoot to one second of output,
/// small beside any budget worth setting.
pub const BUDGET_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// When the run dir is next measured: once per [`BUDGET_SAMPLE_INTERVAL`],
/// the first a full interval after the start.
struct BudgetSampler {
    next: Instant,
}

impl BudgetSampler {
    fn new(start: Instant) -> Self {
        Self {
            next: start + BUDGET_SAMPLE_INTERVAL,
        }
    }

    fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + BUDGET_SAMPLE_INTERVAL;
        true
    }
}

/// A budget is a ceiling the run may reach, not one it must stay under.
fn over_budget(bytes: u64, budget: u64) -> bool {
    bytes > budget
}

/// Bytes under `dir`, files only, symlinks not followed. Entries that
/// vanish or cannot be read mid-walk are skipped: the tool is still writing.
pub fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => dir_bytes(&entry.path()),
            // Not `entry.metadata()`: on Windows that is the directory
            // entry's cached size, which NTFS leaves stale while the tool
            // still holds the file open for writing, so a growing log would
            // never count. A path stat opens the file and reads the live size.
            Ok(kind) if kind.is_file() => {
                std::fs::metadata(entry.path()).map_or(0, |meta| meta.len())
            }
            _ => 0,
        })
        .sum()
}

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
        // its pid names the group. The direct kill always follows: the
        // backstop when killpg fails (ESRCH: the group is already gone), and
        // harmless after it succeeds (the child is unreaped until the wait
        // below, so its pid cannot have been reused).
        // SAFETY: killpg only sends a signal; the pgid is the child's own
        // group, created fresh at spawn, never this process's.
        let _ = unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
        let _ = child.kill();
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
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let err = RunnerError::Spawn {
                program: spec.argv[0].clone(),
                searched: searched_path(&spec.argv[0], &spec.env),
                error,
            };
            // Into the run's own stderr.log as well: under MCP the CLI's
            // stderr is drained and discarded, so a message printed only
            // there would never reach the caller. Best-effort, like
            // tool.pid.
            let _ = std::fs::write(run_dir.join("stderr.log"), format!("panoptest: {err}\n"));
            return Err(err);
        }
    };

    // Best-effort: only an out-of-process cancel depends on this file; the
    // in-process kills below hold the child handle directly.
    let pid = format!("{}\n", child.id());
    let _ = std::fs::write(run_dir.join(TOOL_PID_FILE), &pid);
    if let Some(path) = pid_mirror {
        let _ = std::fs::write(path, &pid);
    }

    let mut sampler = BudgetSampler::new(started);
    loop {
        if let Some(status) = child.try_wait().map_err(RunnerError::Wait)? {
            return Ok(RawResult {
                tool_exit: status.code(),
                timed_out: false,
                budget_exceeded: false,
                duration_secs: started.elapsed().as_secs_f64(),
            });
        }
        if let Some(budget) = spec.artifact_budget
            && sampler.due(Instant::now())
            && over_budget(dir_bytes(run_dir), budget)
        {
            kill_tree(&mut child);
            return Ok(RawResult {
                tool_exit: None,
                timed_out: false,
                budget_exceeded: true,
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
                budget_exceeded: false,
                duration_secs: started.elapsed().as_secs_f64(),
            });
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes past any test budget, then stops by itself after 20 s or 4M
    /// lines (~68 MB), so a broken kill leaves no orphan writing for hours.
    /// tests/core.rs carries a copy; keep the two in step.
    #[cfg(unix)]
    const BOUNDED_WRITER: &str = "end=$(($(date +%s) + 20)); n=0; \
        while [ $n -lt 4000 ] && [ \"$(date +%s)\" -lt \"$end\" ]; do \
        i=0; while [ $i -lt 1000 ]; do echo panoptest-budget; i=$((i + 1)); done; \
        n=$((n + 1)); done";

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
            artifact_budget: None,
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
        assert!(matches!(err, RunnerError::Spawn { .. }), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A program that cannot be found names the PATH it was looked up in —
    /// the suite's own override when it sets one — in the error and in the
    /// run's stderr.log, which is all an MCP caller can read. Discriminates
    /// against the pre-0.5 message, `cannot spawn `x`: <io error>`, which
    /// gave no hint that the lookup ran in someone else's environment.
    #[test]
    fn a_spawn_failure_names_the_path_it_searched() {
        let dir = scratch("spawn-path");
        let mut spec = spec(&["panoptest-no-such-tool"], &dir, None);
        let searched = dir.join("only-here").display().to_string();
        spec.env.insert("PATH".to_string(), searched.clone());
        let err = execute(&spec, &dir).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains(&format!("searched PATH={searched}")),
            "{message}"
        );
        let stored = std::fs::read_to_string(dir.join("stderr.log")).unwrap();
        assert!(stored.contains(&message), "{stored}");

        // A program spelled with a directory is not looked up in PATH, and
        // the message does not pretend it was.
        let missing = dir.join("no-such-dir").join("tool");
        let err = execute(
            &super::RunSpec {
                argv: vec![missing.display().to_string()],
                cwd: dir.clone(),
                env: BTreeMap::new(),
                timeout: None,
                artifact_budget: None,
            },
            &dir,
        )
        .unwrap_err();
        assert!(!err.to_string().contains("searched PATH"), "{err}");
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

    /// A run that writes past its budget is killed — process group and
    /// all — and says why, instead of filling the disk. A writer that ended
    /// by itself would leave `tool_exit` set and the budget unfired.
    #[test]
    fn an_artifact_budget_kills_a_run_that_outgrows_it() {
        let dir = scratch("budget");
        #[cfg(unix)]
        // A shell loop, not `yes`: `yes` can write gigabytes within one
        // sample interval, and the overshoot would land on the test disk.
        let writer: &[&str] = &["sh", "-c", BOUNDED_WRITER];
        #[cfg(windows)]
        // Bounded too (1M lines, ~17 MB), for the same reason.
        let writer: &[&str] = &[
            "cmd",
            "/c",
            "for /l %i in (1,1,1000000) do @echo panoptest-budget",
        ];
        // The cap stays under cargo-mutants' ~43 s test timeout, so a
        // broken budget fails this test instead of timing the run out.
        let mut spec = spec(writer, &dir, Some(Duration::from_secs(10)));
        spec.artifact_budget = Some(64 * 1024);
        let result = execute(&spec, &dir).unwrap();
        assert!(result.budget_exceeded, "the budget never fired");
        assert!(!result.timed_out, "the wall-clock cap fired first");
        assert_eq!(result.tool_exit, None);
        let written = dir_bytes(&dir);
        assert!(written > 64 * 1024, "{written}");
        // Killed, not just reported: nothing writes once the run is over.
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(dir_bytes(&dir), written, "the writer outlived the run");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dir_bytes_counts_nested_files() {
        let dir = scratch("dir-bytes");
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("one"), [0u8; 10]).unwrap();
        std::fs::write(dir.join("a/b/two"), [0u8; 32]).unwrap();
        assert_eq!(dir_bytes(&dir), 42);
        assert_eq!(dir_bytes(&dir.join("missing")), 0);
        // A symlink is not followed: what it points at is not the run's.
        #[cfg(unix)]
        {
            let outside = scratch("dir-bytes-outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("big"), [0u8; 1000]).unwrap();
            std::os::unix::fs::symlink(outside.join("big"), dir.join("link")).unwrap();
            let counted = dir_bytes(&dir);
            let _ = std::fs::remove_dir_all(&outside);
            assert_eq!(counted, 42, "the link target was counted");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sampled once per interval, never at the start; a run dir exactly at
    /// its budget is within it.
    #[test]
    fn the_budget_is_sampled_once_per_interval_and_equal_is_within_it() {
        let t0 = Instant::now();
        let mut sampler = BudgetSampler::new(t0);
        assert!(!sampler.due(t0));
        assert!(!sampler.due(t0 + Duration::from_millis(999)));
        assert!(sampler.due(t0 + Duration::from_secs(1)));
        assert!(!sampler.due(t0 + Duration::from_millis(1500)));
        assert!(sampler.due(t0 + Duration::from_secs(2)));
        assert!(!over_budget(64, 64));
        assert!(over_budget(65, 64));
    }

    /// A backslash names a directory only on Windows; elsewhere it is part
    /// of a file name, and the name is looked up on PATH.
    #[test]
    fn a_backslash_names_a_path_only_on_windows() {
        let env = BTreeMap::from([("PATH".to_string(), "/only/here".to_string())]);
        let expected = (!cfg!(windows)).then(|| "/only/here".to_string());
        assert_eq!(searched_path(r"dir\tool", &env), expected);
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
