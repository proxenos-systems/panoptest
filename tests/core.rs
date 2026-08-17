// SPDX-License-Identifier: MIT OR Apache-2.0
//! Integration tests over the real binary and the on-disk core. Everything
//! here runs without external tools; tests that spawn cargo-nextest or
//! cargo-mutants live in `tests/e2e.rs` under the load-bearing `e2e_` name
//! prefix.

use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_panoptest"))
}

/// clap's default usage-error exit is 2, which the frozen contract reserves
/// for a violated expectation. A regression from `try_parse` back to
/// `parse()` would flip this to 2 — the exact misread (usage error posing as
/// a verdict) panoptest exists to prevent.
#[test]
fn cli_bad_flag_exits_1_never_2() {
    let out = bin().arg("--no-such-flag").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn cli_unknown_subcommand_exits_1() {
    let out = bin().arg("frobnicate").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn cli_no_args_exits_1_and_prints_usage() {
    let out = bin().output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("Usage:"), "expected usage text, got: {text}");
}

#[test]
fn cli_help_exits_0() {
    for flag in ["--help", "-h"] {
        let out = bin().arg(flag).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{flag}");
    }
}

#[test]
fn cli_version_exits_0_and_names_the_crate() {
    let out = bin().arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("panoptest "), "got: {text}");
}
