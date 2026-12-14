// SPDX-License-Identifier: MIT OR Apache-2.0
//! End-to-end honesty tests: the real panoptest binary orchestrating REAL
//! cargo-nextest and cargo-mutants against a copy of the both-colours
//! fixture crate.
//!
//! Test names carry the load-bearing `e2e_` prefix — the self-host
//! `self-tests` suite excludes them by nextest filterset (and panoptest's
//! own zero_selected guard supervises that filter: a rename emptying it
//! exits 4 loudly instead of green).
//!
//! Tool policy: a missing tool is a loud panic with install instructions;
//! `PANOPTEST_ALLOW_MISSING_TOOLS=1` is a deliberate, PRINTING opt-out for
//! local machines. CI installs both tools and never sets it.

use std::path::Path;
use std::process::Command;

mod common;
use common::{Scratch, git};

fn bin() -> Command {
    // Metrics off unless a test opts in: scratch repos sit under target/tmp,
    // inside this repository, whose real ledger they must never touch.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_panoptest"));
    cmd.env("PANOPTEST_METRICS", "off")
        .env_remove("PANOPTEST_METRICS_DIR")
        .env_remove(panoptest::metrics::TEST_PREP_BUDGET_ENV);
    cmd
}

fn require_tool(name: &str, probe: &[&str]) -> bool {
    let ok = Command::new(probe[0])
        .args(&probe[1..])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok {
        return true;
    }
    if std::env::var_os("PANOPTEST_ALLOW_MISSING_TOOLS").is_some() {
        eprintln!("SKIPPED: {name} not installed (PANOPTEST_ALLOW_MISSING_TOOLS=1)");
        return false;
    }
    panic!(
        "{name} is required for the e2e honesty tests; `cargo install {name}` \
         or set PANOPTEST_ALLOW_MISSING_TOOLS=1 to skip LOUDLY"
    );
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "target" || name == ".panoptest" {
            continue;
        }
        let to = dst.join(&name);
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).unwrap();
        }
    }
}

/// A scratch consumer repo: the committed fixture crate copied under
/// `crate/`, plus a panoptest.toml with the given suites (all `cwd =
/// "crate"`).
fn consumer_repo(name: &str, suites: &str) -> Scratch {
    let scratch = Scratch::new(name);
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/both-colours-crate");
    copy_dir(&src, &scratch.path().join("crate"));
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        format!("schema = 1\n\n{suites}"),
    )
    .unwrap();
    scratch
}

fn run_json(scratch: &Scratch, args: &[&str]) -> (Option<i32>, serde_json::Value) {
    run_json_with(scratch, args, &[])
}

/// [`run_json`] with environment overrides (e.g. metrics switched on).
fn run_json_with(
    scratch: &Scratch,
    args: &[&str],
    env: &[(&str, &std::ffi::OsStr)],
) -> (Option<i32>, serde_json::Value) {
    let out = bin()
        .envs(env.iter().copied())
        .args(args)
        .current_dir(scratch.path())
        .output()
        .unwrap();
    let json = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{args:?}: bad json ({e}); stdout: {} stderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code(), json)
}

/// Honesty test 1 e2e: a nextest filter matching nothing is an instrument
/// error under BOTH expectations — and specifically NEVER exit 2, which is
/// what a naive returncode!=0 reading produced in the founding incident
/// (nextest itself exits 4 on zero tests run).
#[test]
fn e2e_zero_selected_never_met() {
    if !require_tool("cargo-nextest", &["cargo", "nextest", "--version"]) {
        return;
    }
    let scratch = consumer_repo(
        "e2e-zero-selected",
        r#"[suite.zero-pass]
cmd = ["cargo", "nextest", "run", "-E", "test(=no_such_test)"]
parser = "nextest"
cwd = "crate"

[suite.zero-fail]
cmd = ["cargo", "nextest", "run", "-E", "test(=no_such_test)"]
parser = "nextest"
expect = "fail"
cwd = "crate"
"#,
    );
    for suite in ["zero-pass", "zero-fail"] {
        let (code, json) = run_json(&scratch, &["run", suite, "--json"]);
        assert_ne!(code, Some(0), "{suite} must not read as met");
        assert_ne!(code, Some(2), "{suite} must not read as violated");
        assert_eq!(code, Some(4), "{suite}");
        assert_eq!(json["verdict"]["reason"], "zero_selected", "{suite}");
        assert_eq!(json["verdict"]["counts"]["tests"]["run"], 0, "{suite}");
    }
}

/// Honesty test 2 e2e, plus the discriminate contract's other colour: a
/// passing suite under expect="fail" is Violated (exit 2); the same suite
/// forced red via the suite env table is Met (exit 0).
#[test]
fn e2e_expect_fail_both_colours() {
    if !require_tool("cargo-nextest", &["cargo", "nextest", "--version"]) {
        return;
    }
    let scratch = consumer_repo(
        "e2e-expect-fail",
        r#"[suite.fail-contract]
cmd = ["cargo", "nextest", "run"]
parser = "nextest"
expect = "fail"
cwd = "crate"

[suite.fail-contract-red]
cmd = ["cargo", "nextest", "run"]
parser = "nextest"
expect = "fail"
cwd = "crate"
env = { PANOPTEST_FIXTURE_BASELINE_RED = "1" }
"#,
    );
    let (code, json) = run_json(&scratch, &["run", "fail-contract", "--json"]);
    assert_eq!(code, Some(2));
    assert_eq!(json["verdict"]["kind"], "violated");
    assert_eq!(json["verdict"]["evidence"], "strong");

    let (code, json) = run_json(&scratch, &["run", "fail-contract-red", "--json"]);
    assert_eq!(code, Some(0));
    assert_eq!(json["verdict"]["kind"], "met");
    // Env-override NAMES (never values) land in the record.
    assert_eq!(
        json["target"]["env_names"][0],
        "PANOPTEST_FIXTURE_BASELINE_RED"
    );
}

/// Honesty test 3 e2e: a red baseline says nothing about mutants — real
/// cargo-mutants exits 4 and panoptest reports baseline_failed, never a
/// verdict in either direction.
#[test]
fn e2e_mutants_baseline_red() {
    if !require_tool("cargo-mutants", &["cargo", "mutants", "--version"]) {
        return;
    }
    let scratch = consumer_repo(
        "e2e-mutants-red",
        r#"[suite.mutants-red]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"
env = { PANOPTEST_FIXTURE_BASELINE_RED = "1" }
"#,
    );
    let (code, json) = run_json(&scratch, &["run", "mutants-red", "--json"]);
    assert_ne!(code, Some(0));
    assert_ne!(code, Some(2));
    assert_eq!(code, Some(4));
    assert_eq!(json["verdict"]["reason"], "baseline_failed");
    assert_eq!(json["tool_exit"], 4);
}

/// Honesty test 4 e2e: a file filter matching nothing generates zero
/// mutants; the tool exits 0 and panoptest still refuses to call it a pass.
/// Also exercises `{file}` templating into `-f`.
#[test]
fn e2e_mutants_zero_generated() {
    if !require_tool("cargo-mutants", &["cargo", "mutants", "--version"]) {
        return;
    }
    let scratch = consumer_repo(
        "e2e-mutants-zero",
        r#"[suite.mutants-file]
cmd = ["cargo", "mutants", "-f", "{file}"]
params = ["file"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"
"#,
    );
    let (code, json) = run_json(
        &scratch,
        &[
            "run",
            "mutants-file",
            "--param",
            "file=src/nope.rs",
            "--json",
        ],
    );
    assert_eq!(code, Some(4));
    assert_eq!(json["verdict"]["reason"], "zero_mutants");
    assert_eq!(json["tool_exit"], 0, "the tool itself exits 0 here");
}

/// Regression (v0.2.1): a consumer whose own `.config/nextest.toml` defines
/// a plain-named test group must still run, and its config must keep
/// nextest's top config priority.
///
/// v0.2.0 handed that file back to nextest through `--tool-config-file` while
/// installing panoptest's generated config in the `--config-file` slot. But
/// nextest requires test groups defined by a TOOL to be namespaced
/// `@tool:<name>:…`, so a repository config — where bare names are the only
/// legal spelling — was rejected at config parse (nextest exit 96), and the
/// suite surfaced as `InstrumentError(unparseable_output)`. That made the
/// nextest parser unusable against exactly the repos that need run isolation.
/// The fixture below is the shape panoptest's own config cannot produce: it
/// has no `[test-groups]` of its own, so CI could never catch this.
#[test]
fn e2e_consumer_nextest_config_governs_the_run() {
    if !require_tool("cargo-nextest", &["cargo", "nextest", "--version"]) {
        return;
    }
    let scratch = consumer_repo(
        "e2e-consumer-config",
        r#"[suite.grouped]
cmd = ["cargo", "nextest", "run"]
parser = "nextest"
cwd = "crate"
"#,
    );
    let config_dir = scratch.path().join("crate/.config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("nextest.toml"),
        "[test-groups]\nserial = { max-threads = 1 }\n\n\
         [[profile.default.overrides]]\nfilter = 'all()'\ntest-group = 'serial'\n",
    )
    .unwrap();

    let (code, json) = run_json(&scratch, &["run", "grouped", "--json"]);
    assert_eq!(code, Some(0), "{json}");
    assert_eq!(json["verdict"]["kind"], "met");
    assert!(
        json["verdict"]["counts"]["tests"]["run"].as_u64().unwrap() >= 1,
        "{json}"
    );

    // The consumer's config keeps the `--config-file` slot (i.e. nextest's own
    // discovery); panoptest's isolation rides the tool slot, where a tool's
    // config belongs. The junit landing in the store proves the isolated
    // profile still resolved from there.
    let argv: Vec<String> = json["target"]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(
        !argv.iter().any(|arg| arg == "--config-file"),
        "panoptest must not claim the consumer's config slot: {argv:?}"
    );
    assert!(
        argv.iter().any(|arg| arg.starts_with("panoptest:")),
        "the isolated config must ride the tool slot: {argv:?}"
    );
    let run_id = json["run_id"].as_str().unwrap();
    let junit = scratch
        .path()
        .join(".panoptest/runs")
        .join(run_id)
        .join("artifacts/nextest/panoptest_isolated/junit.xml");
    assert!(junit.is_file(), "{}", junit.display());
}

/// Honesty test 5, the capstone: the instrument demonstrates BOTH colours
/// end-to-end. A real sweep over the fixture crate is all-caught (Met,
/// exit 0); the same sweep with the killing test disarmed via the suite
/// env table has real survivors (Violated, exit 2, named mutants). If the
/// runner, env plumbing, artifact redirection, parser, or engine lied
/// anywhere, one of the two colours disappears.
#[test]
fn e2e_both_colours() {
    if !require_tool("cargo-mutants", &["cargo", "mutants", "--version"]) {
        return;
    }
    let scratch = consumer_repo(
        "e2e-both-colours",
        r#"[suite.mutants-sweep]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"

[suite.mutants-sweep-weak]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"
env = { PANOPTEST_FIXTURE_WEAKEN = "1" }
"#,
    );
    let (code, json) = run_json(&scratch, &["run", "mutants-sweep", "--json"]);
    assert_eq!(code, Some(0), "{json}");
    assert_eq!(json["verdict"]["kind"], "met");
    let generated = json["verdict"]["counts"]["mutants"]["generated"]
        .as_u64()
        .unwrap();
    assert!(generated >= 1, "a met sweep must have measured something");

    let (code, json) = run_json(&scratch, &["run", "mutants-sweep-weak", "--json"]);
    assert_eq!(code, Some(2), "{json}");
    assert_eq!(json["verdict"]["kind"], "violated");
    let missed = json["verdict"]["counts"]["mutants"]["missed"]
        .as_u64()
        .unwrap();
    assert!(missed >= 1);
    assert!(
        json["verdict"]["violations"][0]
            .as_str()
            .unwrap()
            .contains("src/lib.rs"),
        "violations carry the named mutants"
    );
    // The artifact redirect landed the tool's evidence in the run store.
    let run_id = json["run_id"].as_str().unwrap();
    let missed_txt = scratch
        .path()
        .join(".panoptest/runs")
        .join(run_id)
        .join("artifacts/mutants.out/missed.txt");
    assert!(missed_txt.is_file(), "{}", missed_txt.display());
}

/// A stranger's first run: cargo-nextest / cargo-mutants not installed.
/// cargo itself starts, finds no such subcommand and exits 101 — nextest's
/// own build-failed code — so the reading must be `tool_missing`, never
/// `build_failed` or `unparseable_output`. Runs with no tool requirement:
/// the toolchain's own `bin/` is put first on `PATH`, every `PATH` entry
/// holding a cargo subcommand is dropped, and `CARGO_HOME` (which cargo
/// also searches) points at an empty directory. Colour is forced on and
/// off: CI's `CARGO_TERM_COLOR=always` wraps cargo's error in escapes.
#[test]
fn e2e_missing_cargo_subcommand_reads_tool_missing() {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(sysroot.status.success(), "rustc --print sysroot");
    let toolchain_bin = Path::new(String::from_utf8(sysroot.stdout).unwrap().trim()).join("bin");
    let exe = std::env::consts::EXE_SUFFIX;
    let holds_a_subcommand = |dir: &Path| {
        dir.join(format!("cargo-nextest{exe}")).exists()
            || dir.join(format!("cargo-mutants{exe}")).exists()
    };
    // A packaged install (cargo-nextest beside cargo in /usr/bin) cannot
    // be hidden this way; say so rather than fail on the code.
    assert!(
        !holds_a_subcommand(&toolchain_bin),
        "{} holds cargo-nextest or cargo-mutants beside cargo, so this test \
         cannot hide them; run it with a rustup toolchain",
        toolchain_bin.display()
    );
    let mut path = vec![toolchain_bin];
    path.extend(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|dir| !holds_a_subcommand(dir)),
    );
    let scratch = consumer_repo(
        "e2e-tool-missing",
        r#"[suite.tests]
cmd = ["cargo", "nextest", "run"]
parser = "nextest"
cwd = "crate"

[suite.mutants]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"
"#,
    );
    let empty_cargo_home = scratch.path().join("empty-cargo-home");
    std::fs::create_dir_all(&empty_cargo_home).unwrap();
    for (suite, color) in [
        ("tests", "never"),
        ("tests", "always"),
        ("mutants", "never"),
        ("mutants", "always"),
    ] {
        let out = bin()
            .args(["run", suite, "--json"])
            .current_dir(scratch.path())
            .env("PATH", std::env::join_paths(&path).unwrap())
            .env("CARGO_HOME", &empty_cargo_home)
            .env("CARGO_TERM_COLOR", color)
            .output()
            .unwrap();
        let label = format!("{suite} (CARGO_TERM_COLOR={color})");
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "{label}: bad json ({e}); stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert_eq!(out.status.code(), Some(4), "{label}: {json}");
        assert_eq!(json["verdict"]["reason"], "tool_missing", "{label}: {json}");
        assert_eq!(json["tool_exit"], 101, "{label}: {json}");
    }
}

/// The fixture's killing test with its assertions removed, as a file: the
/// tree a developer has before writing the test that kills the mutants.
const UNASSERTED_KILL_RS: &str = "use both_colours::{describe, is_even};

#[test]
fn kills_all_mutants() {
    let _ = (describe(2), is_even(2));
}

#[test]
fn second_test_for_plural_summary() {}
";

/// A consumer repo under git, so runs carry a repository key and a tree
/// fingerprint, plus a metrics directory outside it.
fn metrics_repo(name: &str, suites: &str) -> (Scratch, Scratch) {
    let scratch = consumer_repo(name, suites);
    std::fs::write(scratch.path().join(".gitignore"), "target/\n.panoptest/\n").unwrap();
    (scratch, Scratch::new(&format!("{name}-metrics")))
}

fn metrics_env(dir: &Scratch) -> [(&'static str, &std::ffi::OsStr); 2] {
    [
        ("PANOPTEST_METRICS", std::ffi::OsStr::new("on")),
        ("PANOPTEST_METRICS_DIR", dir.path().as_os_str()),
    ]
}

/// The headline metric, end to end: real survivors on a tree without the
/// killing assertions, then the same suite catching them once the test is
/// written. Every survivor is one gap found and one gap closed by a change.
#[test]
fn e2e_metrics_count_a_gap_closed_by_a_test_change() {
    if !require_tool("cargo-mutants", &["cargo", "mutants", "--version"]) {
        return;
    }
    let (scratch, metrics) = metrics_repo(
        "e2e-metrics-closed",
        r#"[suite.mutants-sweep]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"
"#,
    );
    let kill = scratch.path().join("crate/tests/kill.rs");
    let asserting = std::fs::read_to_string(&kill).unwrap();
    std::fs::write(&kill, UNASSERTED_KILL_RS).unwrap();
    git::init_committed(scratch.path());
    let env = metrics_env(&metrics);

    let (code, json) = run_json_with(&scratch, &["run", "mutants-sweep", "--json"], &env);
    assert_eq!(code, Some(2), "{json}");
    let missed = json["verdict"]["counts"]["mutants"]["missed"]
        .as_u64()
        .unwrap();
    assert!(missed >= 1, "{json}");

    std::fs::write(&kill, asserting).unwrap();
    let (code, json) = run_json_with(&scratch, &["run", "mutants-sweep", "--json"], &env);
    assert_eq!(code, Some(0), "{json}");

    let (code, summary) = run_json_with(&scratch, &["metrics", "--json"], &env);
    assert_eq!(code, Some(0), "{summary}");
    let gaps = &summary["gaps"];
    assert_eq!(summary["runs"]["total"], 2, "{summary}");
    assert_eq!(gaps["sweeps"], 2, "{summary}");
    assert_eq!(gaps["found"], missed, "{summary}");
    assert_eq!(gaps["closed"], missed, "{summary}");
    assert_eq!(gaps["closed_any_scope"], missed, "{summary}");
    assert_eq!(gaps["not_closed"], 0, "{summary}");
    let closure = &gaps["closures"][0];
    assert_eq!(closure["kind"], "closed", "{summary}");
    assert_eq!(closure["tree_changed"], true, "{summary}");
    assert!(
        closure["gap"]
            .as_str()
            .unwrap()
            .starts_with("crate/src/lib.rs: "),
        "{summary}"
    );
}

/// The same tree caught by a different suite (the strong one, after the
/// env-weakened one missed) is no fix, and is never counted as one.
#[test]
fn e2e_metrics_do_not_credit_a_catch_without_a_change() {
    if !require_tool("cargo-mutants", &["cargo", "mutants", "--version"]) {
        return;
    }
    let (scratch, metrics) = metrics_repo(
        "e2e-metrics-unchanged",
        r#"[suite.mutants-sweep]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"

[suite.mutants-sweep-weak]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"
env = { PANOPTEST_FIXTURE_WEAKEN = "1" }
"#,
    );
    git::init_committed(scratch.path());
    let env = metrics_env(&metrics);

    let (code, json) = run_json_with(&scratch, &["run", "mutants-sweep-weak", "--json"], &env);
    assert_eq!(code, Some(2), "{json}");
    let missed = json["verdict"]["counts"]["mutants"]["missed"]
        .as_u64()
        .unwrap();
    assert!(missed >= 1, "{json}");
    let (code, json) = run_json_with(&scratch, &["run", "mutants-sweep", "--json"], &env);
    assert_eq!(code, Some(0), "{json}");

    let (_, summary) = run_json_with(&scratch, &["metrics", "--json"], &env);
    let gaps = &summary["gaps"];
    assert_eq!(gaps["found"], missed, "{summary}");
    assert_eq!(gaps["caught_other_scope"], missed, "{summary}");
    assert_eq!(gaps["closed"], 0, "{summary}");
    assert_eq!(gaps["closed_any_scope"], 0, "{summary}");
    assert_eq!(gaps["not_closed"], missed, "{summary}");
    assert_eq!(gaps["closures"][0]["tree_changed"], false, "{summary}");
}

/// The option and config-key tables that decide whether a sweep was
/// complete (`src/mutants_args.rs`) must match the installed, pinned
/// cargo-mutants: the options listed are exactly those its `--help` lists,
/// and it accepts each hidden option and alias listed. A new option in a
/// later release would otherwise be read as unknown and mark every sweep
/// using it partial — or, worse, a renamed narrowing option would go
/// unseen. A bump of the cargo-mutants pin fails here until the tables are
/// classified again. (A hidden option a release adds shows in neither
/// `--help` nor the schema: only reading its source finds it.)
#[test]
fn e2e_mutants_option_tables_cover_the_pinned_tool() {
    use panoptest::mutants_args::{ALIASES, CONFIG_KEYS, OPTIONS};
    use std::collections::BTreeSet;

    if !require_tool("cargo-mutants", &["cargo", "mutants", "--version"]) {
        return;
    }
    let help = Command::new("cargo")
        .args(["mutants", "--help"])
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .unwrap();
    assert!(help.status.success(), "{help:?}");
    let help = String::from_utf8(help.stdout).unwrap();
    // Option lines are indented 2 (with a short name) or 6 spaces;
    // descriptions sit deeper.
    let listed: BTreeSet<(String, Option<char>, bool)> = help
        .lines()
        .filter(|line| {
            let indent = line.len() - line.trim_start().len();
            indent <= 6 && line.trim_start().starts_with('-')
        })
        .map(|line| {
            let mut words = line.split_whitespace();
            let mut first = words.next().unwrap();
            let short = first.strip_suffix(',').map(|short| {
                first = words.next().unwrap();
                short.strip_prefix('-').unwrap().chars().next().unwrap()
            });
            let takes_value = words.next().is_some_and(|w| w.starts_with('<'));
            (first.to_string(), short, takes_value)
        })
        .collect();
    let table: BTreeSet<(String, Option<char>, bool)> = OPTIONS
        .iter()
        .filter(|o| !o.hidden)
        .map(|o| (o.long.to_string(), o.short, o.takes_value))
        .collect();
    assert_eq!(table, listed, "`cargo mutants --help` and OPTIONS differ");

    // clap reads every argument before `--version` acts, so the tool
    // exits 0 only when it accepts each one. `true` serves as a value for
    // every option probed here.
    let accepts = |words: &[&str]| {
        Command::new("cargo")
            .arg("mutants")
            .args(words)
            .arg("--version")
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(!accepts(&["--not-an-option"]), "the probe can refuse");
    let hidden = OPTIONS
        .iter()
        .filter(|o| o.hidden)
        .map(|o| (o.long, o.takes_value));
    let aliases = ALIASES.iter().map(|(alias, long)| {
        let opt = OPTIONS.iter().find(|o| o.long == *long).unwrap();
        (*alias, opt.takes_value)
    });
    // `--help` shows a visible alias as `[aliases: name]`, without dashes,
    // in the help block of the option it names: each must be in ALIASES,
    // naming that option.
    let mut option = None;
    let mut visible_aliases = BTreeSet::new();
    for line in help.lines() {
        let indent = line.len() - line.trim_start().len();
        let words: Vec<&str> = line.split_whitespace().collect();
        if indent <= 6 && line.trim_start().starts_with('-') {
            option = words.iter().find(|w| w.starts_with("--")).copied();
        }
        if let Some(names) = line.trim().strip_prefix("[aliases: ") {
            for name in names.trim_end_matches(']').split(", ") {
                let alias = format!("--{name}");
                let named = ALIASES
                    .iter()
                    .find(|(a, _)| *a == alias)
                    .map(|(_, long)| *long);
                assert_eq!(named, option, "{alias} under {option:?}");
                visible_aliases.insert(alias);
            }
        }
    }
    assert!(!visible_aliases.is_empty(), "no `[aliases: …]` line found");
    for (name, takes_value) in hidden.chain(aliases) {
        assert!(
            !listed.iter().any(|(long, _, _)| long == name),
            "{name} is listed by --help"
        );
        let words: &[&str] = if takes_value {
            &[name, "true"]
        } else {
            &[name]
        };
        assert!(accepts(words), "cargo mutants refuses {name}");
    }

    let schema = Command::new("cargo")
        .args(["mutants", "--emit-schema", "config"])
        .output()
        .unwrap();
    assert!(schema.status.success(), "{schema:?}");
    let schema: serde_json::Value = serde_json::from_slice(&schema.stdout).unwrap();
    let keys: BTreeSet<&str> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let table: BTreeSet<&str> = CONFIG_KEYS.iter().map(|(key, _)| *key).collect();
    assert_eq!(table, keys, "the config schema and CONFIG_KEYS differ");
}

/// Every entry in a metrics directory, decoded (one gzip member per run).
fn ledger_entries(dir: &Scratch) -> Vec<serde_json::Value> {
    use std::io::Read;
    let mut entries = Vec::new();
    for item in std::fs::read_dir(dir.path()).unwrap() {
        let path = item.unwrap().path();
        if !path.to_string_lossy().ends_with(".jsonl.gz") {
            continue;
        }
        let mut text = String::new();
        flate2::read::MultiGzDecoder::new(std::fs::File::open(&path).unwrap())
            .read_to_string(&mut text)
            .unwrap();
        entries.extend(text.lines().map(|l| serde_json::from_str(l).unwrap()));
    }
    entries
}

/// Phase 1 of `assess`, end to end: a real sweep's ledger entry names
/// each file it tested, with counts that sum to the verdict's, the file's
/// content id, whether the sweep was complete, the tool's version, and
/// what the run cost.
#[test]
fn e2e_metrics_record_per_file_results_and_timing() {
    if !require_tool("cargo-mutants", &["cargo", "mutants", "--version"]) {
        return;
    }
    let (scratch, metrics) = metrics_repo(
        "e2e-metrics-per-file",
        r#"[suite.mutants-sweep]
cmd = ["cargo", "mutants"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"

[suite.mutants-one]
cmd = ["cargo", "mutants", "--re", "is_even"]
parser = "mutants"
expect = "all-caught"
cwd = "crate"
"#,
    );
    git::init_committed(scratch.path());
    let env = metrics_env(&metrics);
    let (code, json) = run_json_with(&scratch, &["run", "mutants-sweep", "--json"], &env);
    assert_eq!(code, Some(0), "{json}");
    let counts = json["verdict"]["counts"]["mutants"].clone();
    let (code, json) = run_json_with(&scratch, &["run", "mutants-one", "--json"], &env);
    assert_eq!(code, Some(0), "{json}");
    // The jobs setting panoptest inherited reaches the entry.
    let [metrics_on, metrics_dir] = env;
    let two_jobs = [
        metrics_on,
        metrics_dir,
        ("CARGO_MUTANTS_JOBS", std::ffi::OsStr::new("2")),
    ];
    let (code, json) = run_json_with(&scratch, &["run", "mutants-one", "--json"], &two_jobs);
    assert_eq!(code, Some(0), "{json}");

    let entries = ledger_entries(&metrics);
    assert_eq!(entries.len(), 3, "{entries:?}");
    let full = entries
        .iter()
        .find(|e| e["suite"] == "mutants-sweep")
        .unwrap();
    let sweep = &full["mutants"];
    assert_eq!(sweep["completeness"], "complete", "{full}");
    assert_eq!(sweep["cargo_mutants"], "27.1.0", "{full}");
    assert_eq!(sweep["config"], "none", "the fixture has no mutants config");
    let files = sweep["files"].as_object().unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["crate/src/lib.rs"],
        "{full}"
    );
    let lib = &files["crate/src/lib.rs"];
    for class in ["generated", "caught"] {
        assert_eq!(lib[class], counts[class], "{class}: {full}");
    }
    assert!(sweep.get("unplaced").is_none(), "{full}");
    let id = lib["id"].as_str().unwrap();
    let head_id = Command::new("git")
        .args(["rev-parse", "HEAD:crate/src/lib.rs"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    let head_id = String::from_utf8_lossy(&head_id.stdout);
    assert_eq!(
        id,
        &head_id.trim()[..panoptest::metrics::FILE_ID_HEX],
        "the blob's id, cut short"
    );
    let timing = &full["timing"];
    assert_eq!(timing["complete"], true, "{full}");
    assert_eq!(timing["tested"], counts["generated"], "{full}");
    // The jobs setting in force: the inherited environment's, else 1.
    let jobs = std::env::var("CARGO_MUTANTS_JOBS")
        .ok()
        .and_then(|jobs| jobs.parse::<u64>().ok())
        .unwrap_or(1);
    assert_eq!(timing["jobs"], jobs, "{full}");
    // What ran, so its cost can be pooled when read.
    assert_eq!(timing["argv"], sweep["argv"], "{full}");
    assert_eq!(timing["cwd"], "crate", "{full}");
    assert_eq!(timing["config"], "none", "{full}");
    assert_eq!(timing["nextest_config"], "none", "{full}");
    assert_eq!(
        timing["packages"]["both-colours"]["count"], counts["generated"],
        "whose tests ran: {full}"
    );
    assert!(timing["wall_secs"].as_f64().unwrap() > 0.0, "{full}");
    assert!(timing["baseline_secs"].as_f64().unwrap() > 0.0, "{full}");
    // Every seconds value is stored to the millisecond.
    let mut seconds = vec![&timing["wall_secs"], &timing["baseline_secs"]];
    for group in ["outcomes", "packages"] {
        let times = timing[group].as_object().unwrap();
        assert!(!times.is_empty(), "{group}: {full}");
        seconds.extend(times.values().map(|time| &time["secs"]));
    }
    for secs in seconds {
        let text = secs.to_string();
        let decimals = text.split_once('.').map_or(0, |(_, d)| d.len());
        assert!(decimals <= 3, "{text}: {full}");
    }

    // One named function: partial, and it says why. Run twice, the second
    // time with two jobs inherited.
    let ones: Vec<_> = entries
        .iter()
        .filter(|e| e["suite"] == "mutants-one")
        .collect();
    assert_eq!(ones.len(), 2, "{ones:?}");
    for one in &ones {
        assert_eq!(
            one["mutants"]["completeness"],
            serde_json::json!({ "partial": "--re" }),
            "{one}"
        );
    }
    let mut seen: Vec<u64> = ones
        .iter()
        .map(|e| e["timing"]["jobs"].as_u64().unwrap())
        .collect();
    seen.sort_unstable();
    let mut expected = vec![jobs, 2];
    expected.sort_unstable();
    assert_eq!(seen, expected, "{ones:?}");
}
