// SPDX-License-Identifier: MIT OR Apache-2.0
//! Integration tests over the real binary and the on-disk core. Everything
//! here runs without external tools; tests that spawn cargo-nextest or
//! cargo-mutants live in `tests/e2e.rs` under the load-bearing `e2e_` name
//! prefix.

use std::process::Command;

mod common;
use common::Scratch;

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

#[test]
fn init_scaffolds_then_refuses_overwrite() {
    let scratch = Scratch::new("init-scaffolds");
    let out = bin()
        .arg("init")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(scratch.path().join("panoptest.toml").is_file());
    let gitignore = std::fs::read_to_string(scratch.path().join(".gitignore")).unwrap();
    assert!(
        gitignore.lines().any(|l| l == "/.panoptest/"),
        "{gitignore}"
    );

    let again = bin()
        .arg("init")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(1));
    // The gitignore line is appended at most once.
    let gitignore = std::fs::read_to_string(scratch.path().join(".gitignore")).unwrap();
    assert_eq!(
        gitignore.lines().filter(|l| *l == "/.panoptest/").count(),
        1
    );
}

#[test]
fn list_prints_registered_suites() {
    let scratch = Scratch::new("list-suites");
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        "schema = 1\n\n[suite.demo]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\ndescription = \"a demo suite\"\n",
    )
    .unwrap();
    let out = bin()
        .arg("list")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("demo"), "{text}");
    assert!(text.contains("generic/pass"), "{text}");
    assert!(text.contains("a demo suite"), "{text}");
}

#[test]
fn list_without_a_registry_exits_1() {
    let scratch = Scratch::outside_repo("list-no-registry");
    let out = bin()
        .arg("list")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("panoptest init"), "{text}");
}
