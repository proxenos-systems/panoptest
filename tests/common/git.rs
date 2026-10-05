// SPDX-License-Identifier: MIT OR Apache-2.0
//! `git` for test fixtures, isolated from the machine running the tests.
//!
//! One definition, shared: the integration tests reach it as
//! `common::git`, and the library's unit tests include this same file by
//! path (`src/lib.rs`, `test_support`). Every fixture `git` invocation goes
//! through [`command`], so a fixture never depends on the developer's global
//! or system git config — a `commit.gpgsign = true` with an unavailable
//! signing key used to fail every fixture commit, which is a reading about
//! the machine rather than about panoptest.
//!
//! Only fixtures are isolated. The provenance capture panoptest itself runs
//! is production behaviour and keeps inheriting the user's configuration.

// Compiled into several crates (each integration-test binary and the
// library's unit tests); each uses a subset.
#![allow(dead_code)]

use std::path::Path;
use std::process::Command;

/// An empty file standing in for both the global and the system config.
/// Committed rather than created per run, so isolating git leaks nothing.
const EMPTY_CONFIG: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/git/empty.gitconfig"
);

/// Point `command` at empty global and system configs.
///
/// `GIT_CONFIG_GLOBAL` replaces both `~/.gitconfig` and the XDG config
/// (git 2.32+); `GIT_CONFIG_NOSYSTEM` is the older spelling of the system
/// half and is set as well, since it costs nothing. Applied last, so it wins
/// over anything the caller set before.
pub fn isolate(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_GLOBAL", EMPTY_CONFIG)
        .env("GIT_CONFIG_SYSTEM", EMPTY_CONFIG)
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

/// `git -C <dir>`, isolated.
pub fn command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    isolate(&mut command).arg("-C").arg(dir);
    command
}

/// Run an isolated `git` in `dir`, failing the test loudly if it cannot.
pub fn run(dir: &Path, args: &[&str]) {
    let status = command(dir)
        .args(args)
        .status()
        .expect("git is required for the fixture tests");
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

/// Make `dir` a repository on `main` with everything in it committed.
///
/// Quiesced: `git commit` may fork `gc --auto`, which outlives the command
/// that started it and reads under a parallel runner as a leaked process
/// holding a test's output pipe open. A fixture that never needs packing has
/// no business doing either. The identity is passed per invocation because
/// the isolated config has none.
pub fn init_committed(dir: &Path) {
    run(dir, &["-c", "init.defaultBranch=main", "init", "-q", "."]);
    run(dir, &["config", "gc.auto", "0"]);
    run(dir, &["config", "maintenance.auto", "false"]);
    run(dir, &["add", "-A"]);
    run(
        dir,
        &[
            "-c",
            "user.email=test@panoptest.invalid",
            "-c",
            "user.name=panoptest tests",
            "commit",
            "-q",
            "-m",
            "seed",
        ],
    );
}
