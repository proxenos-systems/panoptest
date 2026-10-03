// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared helpers for the integration tests.

use std::path::{Path, PathBuf};

/// A unique scratch directory, removed on drop. Name each scratch after its
/// test so concurrent tests in one binary never collide.
pub struct Scratch(PathBuf);

impl Scratch {
    /// Scratch under `target/tmp` — for tests whose walk-up behaviour is
    /// irrelevant or that need to live near the build tree.
    pub fn new(name: &str) -> Self {
        Self::at(PathBuf::from(env!("CARGO_TARGET_TMPDIR")), name)
    }

    /// Scratch under the system temp dir — for tests that must NOT sit
    /// inside this repository (e.g. registry discovery walking upward would
    /// otherwise find panoptest's own panoptest.toml).
    // This module is compiled per test binary; not every binary uses every
    // helper.
    #[allow(dead_code)]
    pub fn outside_repo(name: &str) -> Self {
        Self::at(std::env::temp_dir(), name)
    }

    fn at(base: PathBuf, name: &str) -> Self {
        let dir = base.join(format!("panoptest-{name}-{}", std::process::id()));
        // A stale dir from a killed earlier run must not leak state in.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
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

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
