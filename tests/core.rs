// SPDX-License-Identifier: MIT OR Apache-2.0
//! Integration tests over the real binary and the on-disk core. Everything
//! here runs without external tools; tests that spawn cargo-nextest or
//! cargo-mutants live in `tests/e2e.rs` under the load-bearing `e2e_` name
//! prefix.

use std::process::Command;

use panoptest::store::{RunRecord, RunTarget, Store};
use panoptest::verdict::{Counts, Evidence, Verdict, VerdictKind};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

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
    // Metrics are off by default; a new registry opts in, visibly.
    let scaffold = std::fs::read_to_string(scratch.path().join("panoptest.toml")).unwrap();
    let (_, _, _, metrics) = panoptest::config::parse_registry(&scaffold).unwrap();
    assert_eq!(metrics.enabled, Some(true), "{scaffold}");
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
    // The gitignore line is appended at most once. Plain `init` refused
    // above before touching .gitignore; `init --mcp` does reach it.
    let again = bin()
        .args(["init", "--mcp"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(0));
    let gitignore = std::fs::read_to_string(scratch.path().join(".gitignore")).unwrap();
    assert_eq!(
        gitignore.lines().filter(|l| *l == "/.panoptest/").count(),
        1
    );
}

/// The scaffold's example is a working registry once uncommented: a
/// stranger's first edit must not be a debugging session (the 0.5 example
/// gate named a suite the example never defined).
#[test]
fn init_example_loads_once_uncommented() {
    let scratch = Scratch::new("init-example");
    let out = bin()
        .arg("init")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let manifest = scratch.path().join("panoptest.toml");
    let scaffold = std::fs::read_to_string(&manifest).unwrap();
    // Uncomment the TOML lines (tables and `key = value`), leave the prose.
    let uncommented: String = scaffold
        .lines()
        .map(|line| match line.strip_prefix("# ") {
            Some(rest)
                if rest.starts_with('[')
                    || rest.split_once(" = ").is_some_and(|(key, _)| {
                        key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                    }) =>
            {
                rest
            }
            _ => line,
        })
        .map(|line| format!("{line}\n"))
        .collect();
    assert_ne!(
        uncommented, scaffold,
        "the scaffold has an example to uncomment"
    );
    std::fs::write(&manifest, &uncommented).unwrap();
    let list = bin()
        .arg("list")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert_eq!(
        list.status.code(),
        Some(0),
        "{uncommented}\nstderr: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert!(stdout.contains("tests"), "{stdout}");
    assert!(stdout.contains("mutants"), "{stdout}");
}

#[test]
fn list_prints_registered_suites() {
    let scratch = Scratch::new("list-suites");
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        "schema = 1\n\n[suite.demo]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\ndescription = \"a demo suite\"\n\n\
         [suite.per_file]\ncmd = [\"echo\", \"{file}\"]\nparams = [\"file\"]\nparser = \"generic\"\n\n\
         [gate.verify]\nsuites = [\"demo\", \"per_file\"]\n",
    )
    .unwrap();
    let out = bin()
        .arg("list")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    // Params are shown exactly where declared; a gate's are its members'.
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        [
            "demo      generic/pass  \u{2014} a demo suite",
            "per_file  generic/pass  params: file",
            "verify  gate  suites: demo, per_file  params: file",
        ],
        "{text}"
    );
}

/// A registry with suites but no gates lists its suites, and only an
/// empty one says nothing is registered.
#[test]
fn list_without_gates_still_lists_suites() {
    let scratch = Scratch::new("list-no-gates");
    let manifest = scratch.path().join("panoptest.toml");
    std::fs::write(
        &manifest,
        "schema = 1\n\n[suite.demo]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    )
    .unwrap();
    let list = || {
        bin()
            .arg("list")
            .current_dir(scratch.path())
            .output()
            .unwrap()
    };
    let text = String::from_utf8(list().stdout).unwrap();
    assert_eq!(text, "demo  generic/pass\n");
    std::fs::write(&manifest, "schema = 1\n").unwrap();
    let text = String::from_utf8(list().stdout).unwrap();
    assert!(text.starts_with("no suites registered in "), "{text}");
}

fn seed_run(store: &Store, id: &str, finished: bool, started: OffsetDateTime) {
    store.create_run_dir(id).unwrap();
    store
        .write_record(&RunRecord {
            schema: 1,
            run_id: id.to_string(),
            parent_run_id: None,
            target: RunTarget::Suite {
                name: "seeded".to_string(),
                argv: vec!["true".to_string()],
                cwd: ".".to_string(),
                env_names: Vec::new(),
            },
            // Fixtures predate provenance deliberately: `None` is the
            // shape a pre-0.3 record deserializes to, and these assert the
            // rest of the view still renders without it.
            context: None,
            started: started.format(&Rfc3339).unwrap(),
            finished: finished.then(panoptest::store::now_rfc3339),
            duration_secs: finished.then_some(0.1),
            tool_exit: finished.then_some(0),
            verdict: finished.then(|| Verdict {
                kind: VerdictKind::Met,
                reason: None,
                evidence: Evidence::Strong,
                counts: Counts::default(),
                violations_total: 0,
                violations: Vec::new(),
            }),
        })
        .unwrap();
}

/// Honesty test 8: prune never deletes the run being written, nor a possibly
/// live (fresh, unfinished) run — while each clause of the frozen retention
/// rule still fires.
#[test]
fn store_prune_never_deletes_live_runs() {
    let scratch = Scratch::new("store-prune");
    let store = Store::open(scratch.path());
    let now = OffsetDateTime::now_utc();
    let id = |hour: u32| format!("20260101-{hour:02}0000Z-1-000001");

    // Oldest first: hour 00 = a stale unfinished run (dead, prunable);
    // hour 01 = a fresh unfinished run (possibly live, protected);
    // hours 02..=09 = finished runs.
    seed_run(&store, &id(0), false, now - time::Duration::hours(2));
    seed_run(&store, &id(1), false, now);
    for hour in 2..=9 {
        seed_run(&store, &id(hour), true, now - time::Duration::hours(1));
    }
    // The run being started right now: dir exists, meta not yet written.
    let new_id = Store::new_run_id();
    store.create_run_dir(&new_id).unwrap();

    store.prune(5, &new_id);

    let exists = |run: &str| store.run_dir(run).is_dir();
    // Kept: the new run and the newest four finished (the retention set)...
    assert!(exists(&new_id));
    for hour in 6..=9 {
        assert!(exists(&id(hour)), "hour {hour} should survive retention");
    }
    // ...and the fresh unfinished run, protected by the live-grace window.
    assert!(exists(&id(1)), "fresh unfinished run must never be pruned");
    // Pruned: finished runs beyond retention (no grace for finished runs)...
    for hour in 2..=5 {
        assert!(!exists(&id(hour)), "hour {hour} should be pruned");
    }
    // ...and the stale unfinished run (interrupted, past the grace window).
    assert!(!exists(&id(0)), "stale unfinished run should be pruned");
}

/// A reader that did not spawn the run reads its liveness from the
/// heartbeat. Discriminates against the age rule both ways, end to end:
/// a ten-minute-old run whose supervisor stopped beating used to read
/// "still running" (exit 1) for the rest of its hour, and an eight-hour run
/// that is still beating used to read interrupted.
#[test]
fn show_reads_liveness_from_the_heartbeat() {
    let scratch = Scratch::new("show-heartbeat");
    std::fs::write(scratch.path().join("panoptest.toml"), "schema = 1\n").unwrap();
    let store = Store::open(scratch.path());
    let now = OffsetDateTime::now_utc();
    let beat_at = |id: &str, at: OffsetDateTime| {
        let path = store.run_dir(id).join(panoptest::store::HEARTBEAT_FILE);
        std::fs::write(&path, "beat\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::from(at))
            .unwrap();
    };
    let stopped = "20260101-010000Z-1-000001";
    seed_run(&store, stopped, false, now - time::Duration::minutes(10));
    beat_at(stopped, now - time::Duration::minutes(5));
    let beating = "20260101-020000Z-1-000001";
    seed_run(&store, beating, false, now - time::Duration::hours(8));
    beat_at(beating, now);

    let show = |id: &str| {
        bin()
            .args(["show", id])
            .current_dir(scratch.path())
            .output()
            .unwrap()
    };
    let out = show(stopped);
    assert_eq!(
        out.status.code(),
        Some(4),
        "a run whose heartbeat stopped is interrupted: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = show(beating);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a beating run is still running, however old: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("still running"));
}

#[test]
fn runs_lists_stored_runs_newest_first() {
    let scratch = Scratch::new("runs-listing");
    std::fs::write(scratch.path().join("panoptest.toml"), "schema = 1\n").unwrap();
    let store = Store::open(scratch.path());
    let now = OffsetDateTime::now_utc();
    seed_run(&store, "20260101-010000Z-1-000001", true, now);
    seed_run(&store, "20260101-020000Z-1-000001", false, now);

    let out = bin()
        .arg("runs")
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next().unwrap();
    assert!(first.starts_with("20260101-020000Z-1-000001"), "{text}");
    assert!(first.contains("running"), "{text}");
    assert!(text.contains("MET"), "{text}");
}

fn write_registry(dir: &std::path::Path, suites: &str) {
    std::fs::write(
        dir.join("panoptest.toml"),
        format!("schema = 1\n\n{suites}"),
    )
    .unwrap();
}

#[test]
fn run_generic_suite_is_met_with_weak_evidence() {
    let scratch = Scratch::new("run-generic-met");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let out = bin()
        .args(["run", "ok"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    // Honesty test 6: weak evidence is always marked, in text...
    assert!(
        text.contains("MET (WEAK evidence: exit code only"),
        "{text}"
    );
    assert!(text.contains("full output: .panoptest/runs/"), "{text}");
}

#[test]
fn run_generic_failing_cmd_is_violated() {
    let scratch = Scratch::new("run-generic-violated");
    write_registry(
        scratch.path(),
        "[suite.bad]\ncmd = [\"cargo\", \"panoptest-no-such-subcommand\"]\nparser = \"generic\"\n",
    );
    let out = bin()
        .args(["run", "bad", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // ...and in JSON.
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["verdict"]["kind"], "violated");
    assert_eq!(json["verdict"]["evidence"], "weak");
}

/// A `[suite.<name>]` table for a declared suite whose command writes
/// `counts` (when given) to the file panoptest names, then exits `exit`.
/// POSIX `sh` elsewhere; PowerShell on Windows, building the JSON's double
/// quotes from `[char]34` so no `"` crosses the Windows command line.
fn declared_suite(name: &str, expect: &str, counts: Option<&str>, exit: i32) -> String {
    let argv: Vec<String> = if cfg!(windows) {
        let write = counts
            .map(|json| {
                assert!(!json.contains(['Q', '\'']), "{json}");
                format!(
                    "Set-Content -LiteralPath $env:PANOPTEST_COUNTS_FILE -Value ('{}'.Replace('Q', [string][char]34)); ",
                    json.replace('"', "Q")
                )
            })
            .unwrap_or_default();
        vec![
            "powershell".into(),
            "-NoProfile".into(),
            "-Command".into(),
            format!("{write}exit {exit}"),
        ]
    } else {
        let write = counts
            .map(|json| format!("printf '%s' '{json}' > \"$PANOPTEST_COUNTS_FILE\"; "))
            .unwrap_or_default();
        vec!["sh".into(), "-c".into(), format!("{write}exit {exit}")]
    };
    // panoptest's template escape for literal braces, then a JSON array of
    // ASCII strings, which is also a TOML array.
    let argv: Vec<String> = argv
        .into_iter()
        .map(|arg| arg.replace('{', "{{").replace('}', "}}"))
        .collect();
    format!(
        "[suite.{name}]\ncmd = {}\nparser = \"declared\"\nexpect = \"{expect}\"\n",
        serde_json::to_string(&argv).unwrap()
    )
}

/// A suite that runs tests its own way hands panoptest its counts in the
/// file named by `PANOPTEST_COUNTS_FILE`; the verdict judges them against
/// the command's exit, and anything else reads as an instrument error.
#[test]
fn run_declared_suite_judges_the_counts_it_wrote() {
    let scratch = Scratch::new("run-declared");
    let suites = [
        declared_suite("clean", "pass", Some(r#"{"run": 2, "failed": 0}"#), 0),
        declared_suite("silent", "pass", None, 0),
        declared_suite("contradicts", "pass", Some(r#"{"run": 1, "failed": 1}"#), 0),
        declared_suite("caught", "fail", Some(r#"{"run": 1, "failed": 1}"#), 1),
        declared_suite("survived", "fail", Some(r#"{"run": 2, "failed": 0}"#), 0),
        declared_suite("nothing", "fail", Some(r#"{"run": 0, "failed": 0}"#), 0),
    ];
    write_registry(scratch.path(), &suites.join("\n"));
    let run = |suite: &str| {
        let out = bin()
            .args(["run", suite, "--json"])
            .current_dir(scratch.path())
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{suite}: {e}\n{}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code(), json)
    };
    let verdict = |json: &serde_json::Value| {
        (
            json["verdict"]["kind"].as_str().unwrap().to_string(),
            json["verdict"]["reason"].as_str().map(str::to_string),
        )
    };

    let (code, json) = run("clean");
    assert_eq!(code, Some(0), "{json}");
    assert_eq!(verdict(&json), ("met".into(), None));
    assert_eq!(json["verdict"]["evidence"], "strong");
    assert_eq!(json["verdict"]["counts"]["tests"]["run"], 2);
    assert_eq!(json["verdict"]["counts"]["tests"]["passed"], 2);
    assert_eq!(json["verdict"]["counts"]["tests"]["failed"], 0);
    // The file the command wrote stays with the run as its evidence.
    let id = json["run_id"].as_str().unwrap();
    let kept = scratch
        .path()
        .join(".panoptest/runs")
        .join(id)
        .join("artifacts/counts.json");
    let kept = std::fs::read_to_string(&kept).unwrap();
    assert!(kept.contains(r#""run": 2"#), "{kept}");

    let (code, json) = run("silent");
    assert_eq!(code, Some(4), "{json}");
    assert_eq!(
        verdict(&json),
        ("instrument_error".into(), Some("unparseable_output".into()))
    );

    let (code, json) = run("contradicts");
    assert_eq!(code, Some(4), "{json}");
    assert_eq!(
        verdict(&json),
        ("instrument_error".into(), Some("tool_error".into()))
    );

    let (code, json) = run("caught");
    assert_eq!(code, Some(0), "{json}");
    assert_eq!(verdict(&json), ("met".into(), None));
    assert_eq!(json["verdict"]["counts"]["tests"]["failed"], 1);

    let (code, json) = run("survived");
    assert_eq!(code, Some(2), "{json}");
    assert_eq!(verdict(&json), ("violated".into(), None));

    let (code, json) = run("nothing");
    assert_eq!(code, Some(4), "{json}");
    assert_eq!(
        verdict(&json),
        ("instrument_error".into(), Some("zero_selected".into()))
    );
}

#[test]
fn check_runs_members_in_order_and_stops_at_first_failure() {
    let scratch = Scratch::new("check-fail-fast");
    write_registry(
        scratch.path(),
        r#"
[suite.first]
cmd = ["cargo", "--version"]
parser = "generic"

[suite.stop]
cmd = ["cargo", "--panoptest-no-such-flag"]
parser = "generic"

[suite.never]
cmd = ["cargo", "--version"]
parser = "generic"

[gate.verify]
suites = ["first", "stop", "never"]
"#,
    );
    let out = bin()
        .args(["check", "verify", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["state"], "finished");
    assert_eq!(json["target"]["kind"], "gate");
    assert_eq!(json["verdict"]["kind"], "violated");
    // All members are generic, so the gate's evidence is weak too.
    assert_eq!(json["verdict"]["evidence"], "weak");
    let members = json["target"]["members"].as_array().unwrap();
    assert_eq!(members[0]["state"], "finished");
    assert_eq!(members[0]["verdict"]["kind"], "met");
    assert_eq!(members[1]["state"], "finished");
    assert_eq!(members[1]["verdict"]["kind"], "violated");
    assert_eq!(members[2]["state"], "pending");
    assert!(members[2]["run_id"].is_null());
    for member in &members[..2] {
        assert!(member["run_id"].as_str().unwrap().len() > 20);
    }
}

#[test]
fn run_spawn_failure_is_instrument_error() {
    let scratch = Scratch::new("run-spawn-fail");
    write_registry(
        scratch.path(),
        "[suite.ghost]\ncmd = [\"panoptest-this-tool-does-not-exist\"]\nparser = \"generic\"\n",
    );
    let out = bin()
        .args(["run", "ghost", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["verdict"]["kind"], "instrument_error");
    assert_eq!(json["verdict"]["reason"], "spawn_failed");
}

#[test]
fn run_timeout_is_instrument_error() {
    let scratch = Scratch::new("run-timeout");
    let sleeper = if cfg!(windows) {
        "[\"ping\", \"-n\", \"60\", \"127.0.0.1\"]"
    } else {
        "[\"sleep\", \"60\"]"
    };
    write_registry(
        scratch.path(),
        &format!("[suite.slow]\ncmd = {sleeper}\nparser = \"generic\"\ntimeout = \"1s\"\n"),
    );
    let out = bin()
        .args(["run", "slow", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["verdict"]["reason"], "timeout");
    // A killed run is never parsed: its evidence is the kill, not the
    // generic parser's weak exit-code reading.
    assert_eq!(json["verdict"]["evidence"], "strong");
}

/// `run --json` and a later `show --json` emit the same canonical
/// serialization, byte for byte — the single-source-of-truth property the
/// M3 MCP facade will inherit (honesty test 10's CLI half).
#[test]
fn run_json_and_show_json_are_byte_identical() {
    let scratch = Scratch::new("run-show-identical");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let run = bin()
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    let run_id = json["run_id"].as_str().unwrap();

    let show = bin()
        .args(["show", run_id, "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(show.status.code(), Some(0));
    assert_eq!(run.stdout, show.stdout);
}

fn id_shaped(line: &str) -> bool {
    regex::Regex::new(r"^\d{8}-\d{6}Z-\d+-\d{6,}$")
        .unwrap()
        .is_match(line)
}

/// The supervisor id handoff: `--print-run-id` puts the id on stderr as the
/// first line, stdout stays pure verdict JSON, and the printed id is the
/// record's id.
#[test]
fn print_run_id_first_stderr_line_is_the_record_id() {
    let scratch = Scratch::new("print-run-id");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let out = bin()
        .args(["run", "ok", "--json", "--print-run-id"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let first = stderr.lines().next().unwrap_or("");
    assert!(id_shaped(first), "first stderr line is not an id: {stderr}");
    // stdout alone still parses as the verdict object — the id never leaks
    // into the JSON stream.
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["run_id"].as_str().unwrap(), first);
}

/// Without the flag the CLI's stderr contract is unchanged: no id line.
#[test]
fn print_run_id_silent_without_the_flag() {
    let scratch = Scratch::new("print-run-id-silent");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let out = bin()
        .args(["run", "ok"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.lines().any(id_shaped),
        "an id-shaped line leaked without the flag: {stderr}"
    );
}

/// An id is released only once its started record exists: a usage error
/// must exit without printing one. Discriminates against printing before
/// suite/param validation or before the record write.
#[test]
fn print_run_id_never_released_on_usage_error() {
    let scratch = Scratch::new("print-run-id-usage");
    write_registry(scratch.path(), "");
    let out = bin()
        .args(["run", "nosuch", "--print-run-id"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.lines().any(id_shaped),
        "an id was released on a usage error: {stderr}"
    );
}

/// `Selection.offset` is for forward reads; a tail read ignores it (the
/// library contract — the CLI never sends one and MCP refuses the pair).
#[test]
fn read_excerpt_tail_ignores_offset() {
    use panoptest::output::{Selection, StreamKind, read_excerpt};

    let scratch = Scratch::new("output-tail-offset");
    let store = Store::open(scratch.path());
    let id = "20260101-000000Z-7-000001";
    seed_run(&store, id, true, OffsetDateTime::now_utc());
    std::fs::write(store.run_dir(id).join("stdout.log"), "a\nb\nc\n").unwrap();
    let selection = Selection {
        grep: None,
        head: None,
        tail: Some(3),
        max_bytes: None,
        offset: 2,
    };
    let excerpt = read_excerpt(&store, id, StreamKind::Stdout, None, &selection).unwrap();
    assert_eq!(excerpt.text, "a\nb\nc\n");
}

/// A forward read from the start never seeks, so a stream that cannot seek
/// (a FIFO a tool left in artifacts/) still reads. Discriminates against
/// seeking at offset 0, which fails there with ESPIPE.
#[cfg(unix)]
#[test]
fn read_excerpt_from_the_start_never_seeks() {
    use panoptest::output::{Selection, StreamKind, read_excerpt};

    let scratch = Scratch::new("output-fifo");
    let store = Store::open(scratch.path());
    let id = "20260101-000000Z-7-000002";
    seed_run(&store, id, true, OffsetDateTime::now_utc());
    let artifacts = store.run_dir(id).join("artifacts");
    std::fs::create_dir_all(&artifacts).unwrap();
    let fifo = artifacts.join("pipe");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo failed");
    // Opening either end blocks until the other opens: write from a thread.
    let writer = {
        let fifo = fifo.clone();
        std::thread::spawn(move || std::fs::write(fifo, "a\nb\n"))
    };
    let selection = Selection {
        grep: None,
        head: None,
        tail: None,
        max_bytes: None,
        offset: 0,
    };
    let excerpt = read_excerpt(&store, id, StreamKind::Artifact, Some("pipe"), &selection);
    // A read that returned without opening the FIFO leaves the writer
    // blocked in open(): open a reader here, held until the join, to release
    // it (harmless when the read did open it: the writer is done).
    let _release = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
    };
    let written = writer.join().unwrap();
    assert_eq!(excerpt.unwrap().text, "a\nb\n");
    written.unwrap();
}

#[test]
fn output_bounded_retrieval_and_traversal_guard() {
    let scratch = Scratch::new("output-retrieval");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let run = bin()
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    let id = json["run_id"].as_str().unwrap();

    // grep selects the version line from the stored stdout stream.
    let out = bin()
        .args(["output", id, "--grep", "^cargo"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("cargo "));

    // The byte cap holds and the truncation marker names the true total.
    let out = bin()
        .args(["output", id, "--max-bytes", "4"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.len() <= 4, "{}", out.stdout.len());
    assert!(String::from_utf8_lossy(&out.stderr).contains("[truncated: showing"));

    // Traversal out of artifacts/ is refused (absolute, .., rooted).
    for bad in ["../meta.json", "/etc/hosts", "a/../../meta.json"] {
        let out = bin()
            .args(["output", id, "--stream", "artifact", "--path", bad])
            .current_dir(scratch.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{bad}");
    }
    // --stream artifact needs --path; --path needs --stream artifact;
    // --head and --tail conflict.
    for args in [
        vec!["output", id, "--stream", "artifact"],
        vec!["output", id, "--path", "x"],
        vec!["output", id, "--head", "1", "--tail", "1"],
    ] {
        let out = bin()
            .args(&args)
            .current_dir(scratch.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
    }
}

/// Ctrl-C forwarding: the tool runs in its own process group (so the
/// terminal's SIGINT no longer reaches it), and the runner forwards the
/// signal as a group kill, then dies signal-fashion WITHOUT writing a
/// finished record. Discrimination proof: without forwarding, the default
/// SIGINT disposition kills the CLI alone and the background sleep survives
/// — the dead-pid assertion trips.
#[cfg(unix)]
#[test]
fn sigint_kills_group_and_leaves_no_verdict() {
    use std::os::unix::process::ExitStatusExt;

    let scratch = Scratch::new("sigint-forwarding");
    write_registry(
        scratch.path(),
        "[suite.slow]\ncmd = [\"sh\", \"-c\", \"sleep 60 & echo $!; wait\"]\nparser = \"generic\"\n",
    );
    let mut cli = bin()
        .args(["run", "slow"])
        .current_dir(scratch.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    // Wait for the run to exist and the shell to print its child's pid.
    let store = Store::open(scratch.path());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (run_id, bg_pid) = loop {
        let found = store.list().unwrap().first().and_then(|id| {
            let text = std::fs::read_to_string(store.run_dir(id).join("stdout.log")).ok()?;
            let pid = text.trim().to_string();
            (!pid.is_empty()).then(|| (id.clone(), pid))
        });
        if let Some(found) = found {
            break found;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the run never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    // What the terminal would do on Ctrl-C: SIGINT to the CLI only (the tool
    // group left the foreground group at spawn).
    // SAFETY: kill sends SIGINT only to the pid of the CLI child this test
    // itself spawned and owns.
    let sent = unsafe { libc::kill(cli.id() as libc::pid_t, libc::SIGINT) };
    assert_eq!(sent, 0, "sending SIGINT to the CLI failed");
    // Bounded: a CLI that ignores the signal would otherwise wait out the
    // tool's `sleep 60`, past cargo-mutants' test timeout.
    let bg_pid_hint = bg_pid.trim().parse::<libc::pid_t>().ok();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        if let Some(status) = cli.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = cli.kill();
            if let Some(pid) = bg_pid_hint {
                // SAFETY: cleanup of the background sleep this test started.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            panic!("the CLI ignored the forwarded SIGINT");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(status.signal(), Some(2), "CLI should die BY the signal");

    // The whole tool group died with it (retry: delivery is asynchronous)...
    let bg_pid: libc::pid_t = bg_pid.trim().parse().expect("a numeric pid");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if !common::pid_is_live(bg_pid) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background pid {bg_pid} survived the forwarded group kill"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // ...and no verdict was fabricated: the record has no finish stamp, so
    // `show` refuses ("no verdict yet", usage error) instead of presenting
    // one. (The fresh unfinished run reads as running under the CLI's grace
    // heuristic; the MCP child table is what upgrades this to an immediate
    // `interrupted`.)
    let record = store.read_record(&run_id).unwrap();
    assert!(record.finished.is_none(), "a finished record was written");
    let show = bin()
        .args(["show", &run_id])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(show.status.code(), Some(1));
}

#[test]
fn run_with_undeclared_param_exits_1() {
    let scratch = Scratch::new("run-bad-param");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let out = bin()
        .args(["run", "ok", "--param", "nope=1"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn show_unknown_run_exits_1() {
    let scratch = Scratch::new("show-unknown");
    write_registry(scratch.path(), "");
    let out = bin()
        .args(["show", "20990101-000000Z-1-000001"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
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

/// A scratch consumer that is its own repository, so HEAD is the fixture's
/// and not the enclosing checkout's.
fn committed_repo(name: &str, suites: &str) -> Scratch {
    let scratch = Scratch::new(name);
    write_registry(scratch.path(), suites);
    git::init_committed(scratch.path());
    scratch
}

/// A verdict must be able to name the tree it came from.
///
/// Discriminates against a record carrying only the suite and the counts:
/// in that shape a run against the wrong worktree is byte-for-byte
/// indistinguishable from a run against the right one, which is how a
/// wrong binding stays silent.
#[test]
fn run_record_names_the_config_root_and_the_commit() {
    let scratch = committed_repo(
        "run-provenance",
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let out = bin()
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let context = &json["context"];

    assert_eq!(
        std::fs::canonicalize(context["config_root"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(scratch.path()).unwrap()
    );
    assert_eq!(context["root_source"], "cwd", "no --root was passed");

    let head = git::command(scratch.path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap().trim().to_string();
    assert_eq!(context["git"]["head"], head);
    assert_eq!(context["git"]["branch"], "main");
    assert_eq!(
        context["git"]["dirty"], false,
        "the run's own store is excluded from the dirty check, so a run \
         against a committed tree reports clean"
    );
    assert!(
        context["git"]["common_dir"]
            .as_str()
            .unwrap()
            .ends_with(".git")
    );
}

/// `--root` binds deliberately and says so, and it is not subject to the
/// worktree boundary. Discriminates against a --root that changes where
/// the run happens without changing what the record claims about it.
#[test]
fn root_flag_binds_deliberately_and_is_recorded() {
    let scratch = committed_repo(
        "run-root-flag",
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let elsewhere = Scratch::new("run-root-flag-elsewhere");
    let out = bin()
        .args(["run", "ok", "--json", "--root"])
        .arg(scratch.path())
        .current_dir(elsewhere.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["context"]["root_source"], "flag");
    assert_eq!(
        std::fs::canonicalize(json["context"]["config_root"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(scratch.path()).unwrap()
    );
}

/// A worktree without its own registry must refuse, not silently bind to
/// the checkout above it. Discriminates against the unbounded walk-up,
/// which returns a confident green about a tree the caller never named.
#[test]
fn a_worktree_without_a_registry_refuses_instead_of_climbing_out() {
    let scratch = committed_repo(
        "run-worktree-escape",
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    // Nested under the checkout, the way Claude Code arranges worktrees.
    let linked = scratch.path().join(".claude/worktrees/side");
    git::run(
        scratch.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            linked.to_str().unwrap(),
        ],
    );
    std::fs::remove_file(linked.join("panoptest.toml")).unwrap();

    let out = bin()
        .args(["run", "ok"])
        .current_dir(&linked)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("outside this git worktree"),
        "the refusal must name why: {stderr}"
    );
    assert!(stderr.contains("panoptest init"), "and the fix: {stderr}");

    // The escape hatch still works when it is spelled deliberately.
    let out = bin()
        .args(["run", "ok", "--root"])
        .arg(scratch.path())
        .current_dir(&linked)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
}

/// A suite whose program cannot be found reads `spawn_failed`, and the run's
/// own stderr.log names the PATH the lookup searched — the one place an MCP
/// caller can read it, since the facade drains the CLI's stderr.
#[test]
fn a_spawn_failure_names_the_searched_path_in_the_run_store() {
    let scratch = Scratch::new("run-spawn-path");
    write_registry(
        scratch.path(),
        "[suite.missing]\ncmd = [\"panoptest-no-such-tool\"]\nparser = \"generic\"\n\
         env = { PATH = \"/nowhere/bin\" }\n",
    );
    let out = bin()
        .args(["run", "missing", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["verdict"]["reason"], "spawn_failed");
    let stderr_log = scratch
        .path()
        .join(json["run_dir"].as_str().unwrap())
        .join("stderr.log");
    let stored = std::fs::read_to_string(stderr_log).unwrap();
    assert!(
        stored.contains("cannot spawn `panoptest-no-such-tool`")
            && stored.contains("searched PATH=/nowhere/bin"),
        "{stored}"
    );
}

/// An opt-in artifact budget ends a run that would otherwise write without
/// bound, and the record names why. The writer stops by itself after 20 s
/// or 4M lines, so a broken kill leaves no orphan writing for hours; it is
/// a copy of `BOUNDED_WRITER` in src/runner.rs, kept in step with it.
#[cfg(unix)]
#[test]
fn an_artifact_budget_ends_a_runaway_run() {
    let scratch = Scratch::new("run-artifact-budget");
    write_registry(
        scratch.path(),
        "[suite.runaway]\n\
         cmd = [\"sh\", \"-c\", \"end=$(($(date +%s) + 20)); n=0; \
         while [ $n -lt 4000 ] && [ \\\"$(date +%s)\\\" -lt \\\"$end\\\" ]; do \
         i=0; while [ $i -lt 1000 ]; do echo panoptest-budget; i=$((i + 1)); done; \
         n=$((n + 1)); done\"]\n\
         parser = \"generic\"\n\
         timeout = \"10s\"\n\
         artifact_budget = \"64K\"\n",
    );
    let out = bin()
        .args(["run", "runaway", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["verdict"]["kind"], "instrument_error");
    assert_eq!(json["verdict"]["reason"], "artifact_budget_exceeded");
    assert_eq!(json["verdict"]["evidence"], "strong");
    assert!(
        json["duration_secs"].as_f64().unwrap() < 10.0,
        "the budget, not the cap, must end it"
    );
    // Killed, not just reported: nothing writes once the run is over.
    let stdout_log = scratch
        .path()
        .join(json["run_dir"].as_str().unwrap())
        .join("stdout.log");
    let written = std::fs::metadata(&stdout_log).unwrap().len();
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(
        std::fs::metadata(&stdout_log).unwrap().len(),
        written,
        "the writer outlived the run"
    );
}

/// `init --mcp` writes the Claude Code registration once, and never
/// rewrites a `.mcp.json` that already exists.
#[test]
fn init_mcp_writes_the_registration_but_never_overwrites() {
    let scratch = Scratch::new("init-mcp");
    let out = bin()
        .args(["init", "--mcp"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let written = std::fs::read_to_string(scratch.path().join(".mcp.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(json["mcpServers"]["panoptest"]["command"], "panoptest");
    assert_eq!(json["mcpServers"]["panoptest"]["args"][0], "mcp");

    let other = Scratch::new("init-mcp-existing");
    let theirs = "{\"mcpServers\": {\"other\": {\"command\": \"x\"}}}\n";
    std::fs::write(other.path().join(".mcp.json"), theirs).unwrap();
    let out = bin()
        .args(["init", "--mcp"])
        .current_dir(other.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(other.path().join(".mcp.json")).unwrap(),
        theirs
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("left unchanged"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A repo initialised before MCP can add it later: `init --mcp` leaves the
/// existing registry alone and still writes `.mcp.json`, where plain
/// `init` refuses.
#[test]
fn init_mcp_in_an_initialised_repo_adds_only_the_registration() {
    let scratch = Scratch::new("init-mcp-later");
    let manifest = scratch.path().join("panoptest.toml");
    let theirs = "schema = 1\n\n[suite.t]\ncmd = [\"true\"]\nparser = \"generic\"\n";
    std::fs::write(&manifest, theirs).unwrap();
    let out = bin()
        .args(["init", "--mcp"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), theirs);
    assert!(scratch.path().join(".mcp.json").is_file());
}

/// Metrics are a by-product: a run whose metrics cannot be written keeps
/// its verdict and exit code, and says on stderr what was not recorded.
#[test]
fn a_metrics_failure_never_changes_a_verdict() {
    let scratch = Scratch::new("core-metrics-failure");
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        "schema = 1\n[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    )
    .unwrap();
    git::init_committed(scratch.path());
    // A regular file where the metrics directory should be.
    let blocker = Scratch::new("core-metrics-failure-blocker");
    let file = blocker.path().join("not-a-dir");
    std::fs::write(&file, "x").unwrap();
    let out = bin()
        .env("PANOPTEST_METRICS", "on")
        .env("PANOPTEST_METRICS_DIR", &file)
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["verdict"]["kind"], "met", "{json}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("panoptest: metrics not recorded: "),
        "{stderr}"
    );
}

/// A mutation sweep whose pre-run queries run out of their budget runs as
/// usual (the same exit code and verdict as the control), but is not
/// recorded, and says so in one stderr line. A test-only variable cuts the
/// budget to nothing; the control, with the real budget, records the same
/// run.
#[test]
fn a_sweep_whose_queries_run_out_of_time_is_not_recorded() {
    let scratch = Scratch::new("core-metrics-prep-budget");
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        "schema = 1\n[suite.sweep]\ncmd = [\"cargo\", \"--version\"]\nparser = \"mutants\"\nexpect = \"all-caught\"\n",
    )
    .unwrap();
    git::init_committed(scratch.path());
    let dir = Scratch::new("core-metrics-prep-budget-dir");
    let run = |budget_ms: Option<&str>| {
        let mut cmd = bin();
        cmd.env("PANOPTEST_METRICS", "on")
            .env("PANOPTEST_METRICS_DIR", dir.path())
            .args(["run", "sweep", "--json"])
            .current_dir(scratch.path());
        if let Some(ms) = budget_ms {
            cmd.env(panoptest::metrics::TEST_PREP_BUDGET_ENV, ms);
        }
        let out = cmd.output().unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        (
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
            json["verdict"].clone(),
        )
    };
    let days = || std::fs::read_dir(dir.path()).unwrap().count();

    let (stderr, late_exit, late_verdict) = run(Some("0"));
    let notes: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("metrics"))
        .collect();
    assert_eq!(
        notes,
        [
            "panoptest: metrics not recorded: the cargo and git queries before the sweep took 0 s or more"
        ],
        "{stderr}"
    );
    assert_eq!(days(), 0, "a sweep out of time is not recorded");

    let (stderr, exit, verdict) = run(None);
    assert!(!stderr.contains("metrics"), "{stderr}");
    assert_eq!(days(), 1, "the same sweep in time is recorded");
    assert!(verdict["kind"].is_string(), "{verdict}");
    assert_eq!(
        (late_exit, &late_verdict),
        (exit, &verdict),
        "a sweep out of time still runs as usual"
    );
}

/// `panoptest metrics` on a repository with no history says so, and its
/// JSON is the experimental summary.
#[test]
fn metrics_with_no_history_says_so() {
    let scratch = Scratch::new("core-metrics-empty");
    std::fs::write(scratch.path().join("panoptest.toml"), "schema = 1\n").unwrap();
    git::init_committed(scratch.path());
    let dir = Scratch::new("core-metrics-empty-dir");
    let run = |args: &[&str]| {
        bin()
            .env("PANOPTEST_METRICS_DIR", dir.path())
            .args(args)
            .current_dir(scratch.path())
            .output()
            .unwrap()
    };
    let out = run(&["metrics"]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.ends_with("no runs recorded\n"), "{text}");
    let out = run(&["metrics", "--json", "--since", "2026-01-01"]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["experimental"], true, "{json}");
    assert_eq!(json["runs"]["total"], 0, "{json}");
    assert_eq!(json["since"], "2026-01-01T00:00:00Z", "{json}");
    let out = run(&["metrics", "--since", "whenever"]);
    assert_ne!(out.status.code(), Some(0));
}

/// git unreachable (an empty `PATH`) in a real repository: the run is
/// tallied in the fallback beside the registry, and `run` and `metrics`
/// both say so on stderr, as does the JSON summary. With git found, the
/// shared ledger is read and nothing is said.
#[test]
fn a_metrics_fallback_beside_a_dot_git_is_announced() {
    let scratch = Scratch::new("core-metrics-fallback");
    // By absolute path, as a TOML string with any escapes it needs: no
    // `PATH` lookup.
    let exe = toml::Value::String(env!("CARGO_BIN_EXE_panoptest").into());
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        format!(
            "schema = 1\n\n[metrics]\nenabled = true\n\n\
             [suite.ok]\ncmd = [{exe}, \"--version\"]\nparser = \"generic\"\n"
        ),
    )
    .unwrap();
    git::init_committed(scratch.path());
    let empty = Scratch::new("core-metrics-fallback-path");
    let run = |args: &[&str], path: Option<&std::path::Path>| {
        let mut cmd = bin();
        cmd.env("PANOPTEST_METRICS", "on")
            .args(args)
            .current_dir(scratch.path());
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
        cmd.output().unwrap()
    };
    let announced = "exists, but git gave no answer about this tree";

    let out = run(&["run", "ok"], Some(empty.path()));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains(announced), "{stderr}");
    let fallback = scratch.path().join(".panoptest").join("metrics");
    let tallied = std::fs::read_dir(&fallback).map_or(0, |dir| dir.count());
    assert!(
        tallied > 0,
        "the run must be tallied in {}",
        fallback.display()
    );

    let out = run(&["metrics"], Some(empty.path()));
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(announced), "{stderr}");
    let out = run(&["metrics", "--json"], Some(empty.path()));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let warning = json["warning"].as_str().unwrap_or_default();
    assert!(warning.contains(announced), "{json}");

    let out = run(&["metrics", "--json"], None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains(announced), "{stderr}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(json.get("warning").is_none(), "{json}");
}

/// A repository with no commit yet also leaves provenance without a git
/// block, with git found and working: the run is tallied in the fallback,
/// and the warning names that cause first, not only git failing.
#[test]
fn a_metrics_fallback_before_the_first_commit_is_announced() {
    let scratch = Scratch::new("core-metrics-no-commit");
    let exe = toml::Value::String(env!("CARGO_BIN_EXE_panoptest").into());
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        format!(
            "schema = 1\n\n[metrics]\nenabled = true\n\n\
             [suite.ok]\ncmd = [{exe}, \"--version\"]\nparser = \"generic\"\n"
        ),
    )
    .unwrap();
    git::run(
        scratch.path(),
        &["-c", "init.defaultBranch=main", "init", "-q", "."],
    );

    let out = bin()
        .env("PANOPTEST_METRICS", "on")
        .args(["run", "ok"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("exists, but git gave no answer about this tree"),
        "{stderr}"
    );
    assert!(stderr.contains("(for example: no commit yet,"), "{stderr}");
    let fallback = scratch.path().join(".panoptest").join("metrics");
    let tallied = std::fs::read_dir(&fallback).map_or(0, |dir| dir.count());
    assert!(
        tallied > 0,
        "the run must be tallied in {}",
        fallback.display()
    );
}

/// A metrics directory that cannot be read as text is refused, loudly —
/// never treated as unset, which would write to the default directory the
/// setting was meant to steer away from.
#[cfg(unix)]
#[test]
fn a_garbled_metrics_dir_is_refused_not_ignored() {
    use std::os::unix::ffi::OsStrExt;
    let scratch = Scratch::new("core-metrics-garbled");
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        "schema = 1\n[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    )
    .unwrap();
    git::init_committed(scratch.path());
    let out = bin()
        .env("PANOPTEST_METRICS", "on")
        .env(
            "PANOPTEST_METRICS_DIR",
            std::ffi::OsStr::from_bytes(b"/tmp/\xff"),
        )
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("metrics not recorded: PANOPTEST_METRICS_DIR is not valid UTF-8"),
        "{stderr}"
    );
    assert!(!scratch.path().join(".git/panoptest/metrics").exists());
}

/// Metrics off means no side effects at all: not even a warning about a
/// metrics setting that would never have been used.
#[cfg(unix)]
#[test]
fn metrics_switched_off_reads_no_other_setting() {
    use std::os::unix::ffi::OsStrExt;
    let scratch = Scratch::new("core-metrics-off-quiet");
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        "schema = 1\n[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    )
    .unwrap();
    git::init_committed(scratch.path());
    let out = bin()
        .env("PANOPTEST_METRICS", "off")
        .env(
            "PANOPTEST_METRICS_DIR",
            std::ffi::OsStr::from_bytes(b"/tmp/\xff"),
        )
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("metrics"), "{stderr}");
}

/// Metrics are off unless switched on: with no `[metrics]` table and no
/// environment setting, a run writes nothing into the repository's git
/// directory.
#[test]
fn metrics_are_off_unless_switched_on() {
    let scratch = Scratch::new("core-metrics-default-off");
    std::fs::write(
        scratch.path().join("panoptest.toml"),
        "schema = 1\n[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    )
    .unwrap();
    git::init_committed(scratch.path());
    let out = bin()
        .env_remove("PANOPTEST_METRICS")
        .env_remove("PANOPTEST_METRICS_DIR")
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(!scratch.path().join(".git/panoptest").exists());
    assert!(!scratch.path().join(".panoptest/metrics").exists());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("metrics"));
}

/// Metrics written in format version 1 are history a consumer started
/// collecting before the first release (tests/fixtures/metrics/v1): every
/// later build must read all of it — a new entry version keeps reading
/// version 1, or migrates it — never quietly count it as skipped lines.
#[test]
fn version_1_metrics_files_stay_readable() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/metrics/v1");
    let ledger = panoptest::metrics::read_dir(&dir).unwrap();
    assert_eq!(ledger.entries.len(), 19);
    assert_eq!((ledger.skipped_lines, ledger.damaged_segments), (0, 0));
    assert!(ledger.entries.iter().all(|entry| entry.v == 1));
    let sweeps: Vec<_> = ledger
        .entries
        .iter()
        .filter_map(|entry| entry.mutants.as_ref())
        .collect();
    assert_eq!(sweeps.len(), 6);
    assert!(
        sweeps
            .iter()
            .all(|sweep| sweep.argv.first().map(String::as_str) == Some("cargo"))
    );
}
