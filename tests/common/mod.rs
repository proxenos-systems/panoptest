// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared helpers for the integration tests.

use std::path::PathBuf;

pub mod git;
mod scratch;
pub use scratch::Scratch;

impl Scratch {
    /// Scratch under `target/tmp` — for tests whose walk-up behaviour is
    /// irrelevant or that need to live near the build tree. (Here rather
    /// than in `scratch.rs`: `CARGO_TARGET_TMPDIR` exists only for
    /// integration tests, and that file is also compiled into the library's
    /// unit tests.)
    pub fn new(name: &str) -> Self {
        Self::at(PathBuf::from(env!("CARGO_TARGET_TMPDIR")), name)
    }
}

/// Whether `pid` is still a live process, with `libc::kill(pid, 0)` as the
/// liveness probe.
///
/// A signalled grandchild can sit unreaped as a zombie when PID 1 is not a
/// real init (dev containers, CI sandboxes): `kill -0` succeeds there even
/// though the process is gone. Reading `/proc` treats that as dead, which
/// is what "survived the kill" is actually asking.
#[cfg(unix)]
#[allow(dead_code)] // compiled per test binary; not every binary uses it
pub fn pid_is_live(pid: libc::pid_t) -> bool {
    // SAFETY: kill(pid, 0) performs error checking only — it sends no
    // signal — on a pid this test read from its own child's output.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            // The comm field is `(`..`)` and may hold spaces; the state
            // character is the first field after it closes.
            match stat.rfind(')') {
                Some(close) => !stat[close + 1..].trim_start().starts_with('Z'),
                None => true,
            }
        }
        // Raced with the reap, or a platform without procfs: trust kill.
        Err(_) => true,
    }
}
