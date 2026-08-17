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

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
