// SPDX-License-Identifier: MIT OR Apache-2.0
//! A drop-guarded scratch directory.
//!
//! Shared like `git.rs`: the integration tests reach it as
//! `common::Scratch`, and the library's unit tests include this same file by
//! path. The guard is the point — a fixture removed only by the last line of
//! its test is never removed when that test fails, and every failed run
//! leaves its directories behind.

// Compiled into several crates; each uses a subset.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// A unique scratch directory, removed on drop — including while a failing
/// test unwinds. Name each scratch after its test so concurrent tests in one
/// binary never collide.
pub struct Scratch(PathBuf);

impl Scratch {
    /// Scratch under the system temp dir — for tests that must NOT sit
    /// inside this repository (e.g. registry discovery walking upward would
    /// otherwise find panoptest's own panoptest.toml).
    pub fn outside_repo(name: &str) -> Self {
        Self::at(std::env::temp_dir(), name)
    }

    pub fn at(base: PathBuf, name: &str) -> Self {
        let dir = base.join(format!("panoptest-{name}-{}", std::process::id()));
        // A stale dir from a killed earlier run (a pid reused) must not leak
        // state in.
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
