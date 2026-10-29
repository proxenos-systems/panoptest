// SPDX-License-Identifier: MIT OR Apache-2.0
//! The cargo-nextest parser: junit-first, summary-line fallback.
//!
//! JUnit-first: a recognized `cargo nextest run` invocation is augmented
//! with a tool config and store directory unique to this panoptest run.
//! Unknown wrappers retain the snapshot-based configured-JUnit lookup; on
//! any doubt the parser falls back to the summary line, which is still
//! strong evidence. Capture-pinned facts (fixtures README):
//! the summary lands on stderr, its failed clause is omitted when zero, a
//! Summary line and a junit report are produced even at zero selected, and
//! output may carry ANSI escapes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use regex::Regex;

use super::{ParseOutcome, TestEvidenceSource, read_tail, strip_ansi};
use crate::store::INTERNAL_NEXTEST_PROFILE_ENV;
use crate::verdict::{Reason, TestCounts};

/// The summary line is terminal; never slurp a whole log to find it.
const TAIL_BYTES: u64 = 64 * 1024;

/// Pre-spawn state for the staleness guard.
pub struct Prep {
    junit_path: Option<PathBuf>,
    /// `(mtime, len)` of the junit file before the run, if it existed.
    snapshot: Option<(SystemTime, u64)>,
}

const ISOLATED_PROFILE: &str = "panoptest_isolated";

fn file_sig(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Mirror nextest's own profile resolution: CLI flag beats NEXTEST_PROFILE
/// (the suite's env override beats the inherited one) beats "default".
fn profile(argv: &[String], suite_env: &BTreeMap<String, String>) -> String {
    for (i, arg) in argv.iter().enumerate() {
        if (arg == "-P" || arg == "--profile")
            && let Some(value) = argv.get(i + 1)
        {
            return value.clone();
        }
        if let Some(value) = arg.strip_prefix("-P=") {
            return value.to_string();
        }
        if let Some(value) = arg.strip_prefix("--profile=") {
            return value.to_string();
        }
    }
    suite_env
        .get("NEXTEST_PROFILE")
        .cloned()
        .or_else(|| suite_env.get(INTERNAL_NEXTEST_PROFILE_ENV).cloned())
        .or_else(|| std::env::var(INTERNAL_NEXTEST_PROFILE_ENV).ok())
        .or_else(|| std::env::var("NEXTEST_PROFILE").ok())
        .unwrap_or_else(|| "default".to_string())
}

/// Where this run's junit report will land, if the consuming repo
/// configures one: `<target-dir>/nextest/<profile>/<path>`, with the path
/// from `[profile.<p>.junit]` (inheriting `[profile.default.junit]`) and
/// the target dir honoring CARGO_TARGET_DIR (suite env over inherited).
fn locate_junit(
    cwd: &Path,
    argv: &[String],
    suite_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let profile = profile(argv, suite_env);
    let text = std::fs::read_to_string(cwd.join(".config").join("nextest.toml")).ok()?;
    // NB: `toml::from_str`, not `str::parse::<Value>` — the latter parses a
    // TOML value expression, not a document, and returns Err on any real
    // config file (which a `.ok()?` would silently swallow into "no junit").
    let value: toml::Value = toml::from_str(&text).ok()?;
    let junit_path_of = |p: &str| -> Option<String> {
        value
            .get("profile")?
            .get(p)?
            .get("junit")?
            .get("path")?
            .as_str()
            .map(str::to_string)
    };
    let junit_rel = junit_path_of(&profile).or_else(|| junit_path_of("default"))?;
    let target = suite_env
        .get("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("target"));
    let target = if target.is_absolute() {
        target
    } else {
        cwd.join(target)
    };
    Some(target.join("nextest").join(&profile).join(junit_rel))
}

/// Strip the one option panoptest owns: the profile selector, which it
/// replaces with the isolated profile (the original is recorded as that
/// profile's `inherits` source). Everything else is left verbatim — in
/// particular `--config-file`, which belongs to the consumer: panoptest must
/// never claim nextest's top config slot, or the repository config it
/// displaces stops governing the run.
fn remove_owned_options(argv: &mut Vec<String>) {
    // An iterator, not index arithmetic: nothing here can loop forever.
    let mut args = std::mem::take(argv).into_iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            argv.push(arg);
            argv.extend(args);
            break;
        }
        if arg == "-P" || arg == "--profile" {
            args.next(); // its value
        } else if !(arg.starts_with("-P=") || arg.starts_with("--profile=")) {
            argv.push(arg);
        }
    }
}

pub fn prepare(
    run_dir: &Path,
    cwd: &Path,
    argv: &mut Vec<String>,
    suite_env: &mut BTreeMap<String, String>,
) -> Result<Prep, String> {
    if argv.first().is_some_and(|arg| arg == "cargo")
        && argv.get(1).is_some_and(|arg| arg == "nextest")
        && argv.get(2).is_some_and(|arg| arg == "run")
    {
        let inherited = profile(argv, suite_env);
        suite_env.insert(INTERNAL_NEXTEST_PROFILE_ENV.to_string(), inherited.clone());
        remove_owned_options(argv);
        let config_path = run_dir.join("nextest-tool.toml");
        let store_dir = run_dir.join("artifacts").join("nextest");
        let inherited = toml::Value::String(inherited).to_string();
        let store_dir_toml =
            toml::Value::String(store_dir.to_string_lossy().into_owned()).to_string();
        let config = format!(
            "[store]\ndir = {store_dir_toml}\n\
             [profile.{ISOLATED_PROFILE}]\ninherits = {inherited}\n\
             [profile.{ISOLATED_PROFILE}.junit]\npath = \"junit.xml\"\n"
        );
        std::fs::write(&config_path, config)
            .map_err(|e| format!("cannot write isolated nextest config: {e}"))?;
        // The tool slot is where a tool's config belongs: it ranks BELOW the
        // repository's own `.config/nextest.toml` (which nextest resolves for
        // itself, from the cargo workspace root) and above nextest's defaults.
        // Handing the repository config through this slot instead — as v0.2.0
        // did — both demoted it and made it illegal, since nextest requires
        // test groups defined by a tool to be namespaced `@tool:<name>:…`
        // while a repository config may only use bare names.
        argv.splice(
            3..3,
            [
                "--tool-config-file".to_string(),
                format!("panoptest:{}", config_path.to_string_lossy()),
                "--profile".to_string(),
                ISOLATED_PROFILE.to_string(),
            ],
        );
        return Ok(Prep {
            junit_path: Some(store_dir.join(ISOLATED_PROFILE).join("junit.xml")),
            snapshot: None,
        });
    }
    let junit_path = locate_junit(cwd, argv, suite_env);
    let snapshot = junit_path.as_deref().and_then(file_sig);
    Ok(Prep {
        junit_path,
        snapshot,
    })
}

/// nextest's own exit codes for "no test ran because the run could not be
/// set up" (nextest-metadata `NextestExitCode::BUILD_FAILED` and
/// `TEST_LIST_CREATION_FAILED`; both reproduced against 0.9.137).
const BUILD_FAILED_EXIT: i32 = 101;
const TEST_LIST_FAILED_EXIT: i32 = 104;

pub fn parse(prep: &Prep, run_dir: &Path, tool_exit: Option<i32>) -> ParseOutcome {
    // Decided from the exit code before any artifact is read, as the
    // mutants parser does for a red baseline: nextest has already said
    // what happened, and neither case leaves a report or a Summary line to
    // parse — falling through would blame panoptest's parser for a broken
    // build. cargo exits 101 too when cargo-nextest (or a wrapper such as
    // cargo-llvm-cov) is not installed, so that case is told apart first,
    // by cargo's own error line.
    if super::cargo_subcommand_missing(run_dir, tool_exit) {
        return ParseOutcome::Broken(Reason::ToolMissing);
    }
    match tool_exit {
        Some(BUILD_FAILED_EXIT) => return ParseOutcome::Broken(Reason::BuildFailed),
        Some(TEST_LIST_FAILED_EXIT) => return ParseOutcome::Broken(Reason::ListFailed),
        _ => {}
    }
    if let Some(path) = &prep.junit_path
        && let Some(now) = file_sig(path)
        // Fresh iff the signature changed across the run (or the file newly
        // exists). An unchanged signature means this run never wrote it.
        && prep.snapshot != Some(now)
        && let Ok(text) = std::fs::read_to_string(path)
        && let Some(mut outcome) = parse_junit(&text)
    {
        // A cancelled run's report simply omits the tests it never started;
        // only the runner's own summary says how many there were.
        if let ParseOutcome::Tests { counts, .. } = &mut outcome {
            counts.not_run = reported_not_run(run_dir);
        }
        return outcome;
    }
    parse_summary_streams(run_dir)
}

/// Count testcase NODES rather than trusting the root's summary attributes
/// — nodes are the evidence. A testcase with a `skipped` child is skipped;
/// `failure` and `error` children both count as failed.
fn parse_junit(text: &str) -> Option<ParseOutcome> {
    let doc = roxmltree::Document::parse(text).ok()?;
    if !doc
        .descendants()
        .any(|n| n.has_tag_name("testsuites") || n.has_tag_name("testsuite"))
    {
        return None;
    }
    let mut counts = TestCounts::default();
    let mut failed_names = Vec::new();
    for case in doc.descendants().filter(|n| n.has_tag_name("testcase")) {
        if case.children().any(|c| c.has_tag_name("skipped")) {
            counts.skipped += 1;
            continue;
        }
        counts.run += 1;
        let failed = case
            .children()
            .any(|c| c.has_tag_name("failure") || c.has_tag_name("error"));
        if failed {
            counts.failed += 1;
            let name = case.attribute("name").unwrap_or("?");
            failed_names.push(match case.attribute("classname") {
                Some(class) if !class.is_empty() => format!("{class}::{name}"),
                _ => name.to_string(),
            });
        } else {
            counts.passed += 1;
        }
    }
    Some(ParseOutcome::Tests {
        counts,
        failed: failed_names,
        source: TestEvidenceSource::Junit,
    })
}

/// The final summary. A cancelled run (fail-fast, an interrupt) spells its
/// count `M/N tests run`: M started of N selected (skipped tests are not in
/// N — capture-pinned, `summary-cancelled-skipped.txt`).
fn summary_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^\s*Summary\s+\[[^\]]*\]\s+(\d+)(?:/(\d+))? tests? run: (\d+) passed(?: \([^)]*\))?(?:, (\d+) failed(?: \([^)]*\))?)?, (\d+) skipped\r?$",
        )
        .expect("summary regex compiles")
    })
}

/// nextest's cancellation warning, e.g. `warning: 3/4 tests were not run
/// due to test failure`. The fallback when no `M/N` summary is in reach.
fn not_run_warning_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^warning: (\d+)/\d+ tests? (?:were|was) not run\b")
            .expect("not-run warning regex compiles")
    })
}

fn fail_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*FAIL \[[^\]]*\]\s+(?:\(\d+/\d+\)\s+)?(.+?)\r?$")
            .expect("fail-line regex compiles")
    })
}

/// Parse one stripped stream tail; the LAST Summary match wins (test output
/// could theoretically embed the word; the real summary is terminal).
fn parse_summary_text(text: &str) -> Option<ParseOutcome> {
    let m = summary_re().captures_iter(text).last()?;
    let num = |i: usize| m.get(i).map_or(0, |g| g.as_str().parse().unwrap_or(0));
    let counts = TestCounts {
        run: num(1),
        passed: num(3),
        failed: num(4), // clause absent when zero (capture-pinned)
        skipped: num(5),
        not_run: not_run_in(text),
    };
    let mut failed_names: Vec<String> = Vec::new();
    for cap in fail_line_re().captures_iter(text) {
        let name = cap[1].trim().to_string();
        if !failed_names.contains(&name) {
            failed_names.push(name);
        }
    }
    Some(ParseOutcome::Tests {
        counts,
        failed: failed_names,
        source: TestEvidenceSource::SummaryLine,
    })
}

/// How many selected tests the runner reports it never started, if it
/// reported a cancellation at all: `N − M` from an `M/N` summary, else the
/// count in the not-run warning.
fn not_run_in(text: &str) -> Option<u64> {
    if let Some(m) = summary_re().captures_iter(text).last()
        && let (Some(run), Some(selected)) = (m.get(1), m.get(2))
    {
        let run: u64 = run.as_str().parse().ok()?;
        let selected: u64 = selected.as_str().parse().ok()?;
        return Some(selected.saturating_sub(run));
    }
    let m = not_run_warning_re().captures_iter(text).last()?;
    m[1].parse().ok()
}

/// [`not_run_in`] over the stored streams, for the junit path.
fn reported_not_run(run_dir: &Path) -> Option<u64> {
    ["stderr.log", "stdout.log"].iter().find_map(|stream| {
        let text = read_tail(&run_dir.join(stream), TAIL_BYTES)?;
        not_run_in(&strip_ansi(&text))
    })
}

/// The summary lands on stderr (capture-pinned); stdout is the hedge.
fn parse_summary_streams(run_dir: &Path) -> ParseOutcome {
    for stream in ["stderr.log", "stdout.log"] {
        if let Some(text) = read_tail(&run_dir.join(stream), TAIL_BYTES)
            && let Some(outcome) = parse_summary_text(&strip_ansi(&text))
        {
            return outcome;
        }
    }
    ParseOutcome::Broken(Reason::UnparseableOutput)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/nextest")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn summary_counts(name: &str) -> TestCounts {
        match parse_summary_text(&strip_ansi(&fixture(name))) {
            Some(ParseOutcome::Tests { counts, source, .. }) => {
                assert_eq!(source, TestEvidenceSource::SummaryLine);
                counts
            }
            other => panic!("{name}: expected Tests, got {other:?}"),
        }
    }

    #[test]
    fn summary_fixtures_parse() {
        // Real captures: the failed clause is omitted when zero.
        assert_eq!(
            summary_counts("summary-pass.txt"),
            TestCounts {
                run: 2,
                passed: 2,
                failed: 0,
                skipped: 0,
                not_run: None,
            }
        );
        assert_eq!(
            summary_counts("summary-fail.txt"),
            TestCounts {
                run: 2,
                passed: 1,
                failed: 1,
                skipped: 0,
                not_run: None,
            }
        );
        // The founding shape: 0 tests run still yields a Summary line.
        assert_eq!(
            summary_counts("summary-zero.txt"),
            TestCounts {
                run: 0,
                passed: 0,
                failed: 0,
                skipped: 2,
                not_run: None,
            }
        );
        // Singular "1 test run"; filtered-out tests count as skipped.
        assert_eq!(
            summary_counts("summary-single.txt"),
            TestCounts {
                run: 1,
                passed: 1,
                failed: 0,
                skipped: 1,
                not_run: None,
            }
        );
        // ANSI-colored output parses after stripping.
        assert_eq!(
            summary_counts("summary-pass-ansi.txt"),
            TestCounts {
                run: 2,
                passed: 2,
                failed: 0,
                skipped: 0,
                not_run: None,
            }
        );
        // Synthetic: parentheticals and CRLF.
        assert_eq!(summary_counts("summary-flaky.txt").passed, 3);
        assert_eq!(summary_counts("summary-leaky.txt").passed, 2);
        assert_eq!(summary_counts("summary-crlf.txt").run, 2);
    }

    #[test]
    fn summary_fail_names_are_extracted_and_deduped() {
        match parse_summary_text(&fixture("summary-fail.txt")) {
            Some(ParseOutcome::Tests { failed, .. }) => {
                // The FAIL line appears twice (progress + final list); the
                // name is kept once, with the (N/M) counter stripped.
                assert_eq!(failed, vec!["both-colours::kill kills_all_mutants"]);
            }
            other => panic!("expected Tests, got {other:?}"),
        }
    }

    #[test]
    fn junit_fixtures_parse() {
        match parse_junit(&fixture("junit-pass.xml")) {
            Some(ParseOutcome::Tests { counts, source, .. }) => {
                assert_eq!(source, TestEvidenceSource::Junit);
                assert_eq!(counts.run, 2);
                assert_eq!(counts.failed, 0);
                assert_eq!(counts.passed, 2);
            }
            other => panic!("{other:?}"),
        }
        match parse_junit(&fixture("junit-fail.xml")) {
            Some(ParseOutcome::Tests { counts, failed, .. }) => {
                assert_eq!(counts.run, 2);
                assert_eq!(counts.failed, 1);
                assert_eq!(counts.passed, 1);
                assert_eq!(failed, vec!["both-colours::kill::kills_all_mutants"]);
            }
            other => panic!("{other:?}"),
        }
        // A junit report with zero testcases is evidence of zero selected,
        // not an unparseable file.
        match parse_junit(&fixture("junit-zero.xml")) {
            Some(ParseOutcome::Tests { counts, .. }) => assert_eq!(counts.run, 0),
            other => panic!("{other:?}"),
        }
        assert!(parse_junit("not xml at all").is_none());
        assert!(parse_junit("<random/>").is_none());
    }

    #[test]
    fn profile_resolution_order() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let no_env = BTreeMap::new();
        let env: BTreeMap<String, String> =
            [("NEXTEST_PROFILE".to_string(), "ci".to_string())].into();
        assert_eq!(
            profile(&argv(&["cargo", "nextest", "run"]), &no_env),
            "default"
        );
        assert_eq!(
            profile(&argv(&["cargo", "nextest", "run", "-P", "quick"]), &env),
            "quick"
        );
        assert_eq!(
            profile(&argv(&["cargo", "nextest", "run", "--profile=quick"]), &env),
            "quick"
        );
        // The suite env override beats the default when no flag is given.
        assert_eq!(profile(&argv(&["cargo", "nextest", "run"]), &env), "ci");
    }

    /// The whole isolated-JUnit path through prepare.
    #[test]
    fn a_recognized_nextest_run_parses_its_isolated_junit() {
        let cwd =
            std::env::temp_dir().join(format!("panoptest-nextest-locate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cwd);
        std::fs::create_dir_all(cwd.join(".config")).unwrap();
        std::fs::write(
            cwd.join(".config/nextest.toml"),
            "# junit on\n[profile.default.junit]\npath = \"junit.xml\"\n",
        )
        .unwrap();

        let mut argv: Vec<String> = ["cargo", "nextest", "run", "--locked"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let run_dir = cwd.join("rundir");
        std::fs::create_dir_all(run_dir.join("artifacts")).unwrap();
        let mut env = BTreeMap::new();
        let prep = prepare(&run_dir, &cwd, &mut argv, &mut env).unwrap();
        let junit_dir = run_dir.join("artifacts/nextest/panoptest_isolated");
        std::fs::create_dir_all(&junit_dir).unwrap();
        // The simulated run writes the parser-owned report.
        std::fs::write(junit_dir.join("junit.xml"), fixture("junit-fail.xml")).unwrap();

        // No stderr.log at all: only the junit path can serve this parse.
        match parse(&prep, &run_dir, Some(100)) {
            ParseOutcome::Tests { counts, source, .. } => {
                assert_eq!(source, TestEvidenceSource::Junit);
                assert_eq!(counts.failed, 1);
            }
            other => panic!("junit-first did not fire: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn isolated_options_land_before_the_test_argument_separator() {
        let cwd =
            std::env::temp_dir().join(format!("panoptest-nextest-argv-{}", std::process::id()));
        let run_dir = cwd.join("run");
        std::fs::create_dir_all(run_dir.join("artifacts")).unwrap();
        let mut argv = [
            "cargo",
            "nextest",
            "run",
            "-P",
            "quick",
            "-E",
            "all()",
            "--",
            "--profile",
            "test-argument",
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
        let mut env = BTreeMap::new();
        prepare(&run_dir, &cwd, &mut argv, &mut env).unwrap();
        let separator = argv.iter().position(|arg| arg == "--").unwrap();
        let profile = argv.iter().position(|arg| arg == "--profile").unwrap();
        assert!(profile < separator, "{argv:?}");
        assert_eq!(&argv[separator + 1..], ["--profile", "test-argument"]);
        let config = std::fs::read_to_string(run_dir.join("nextest-tool.toml")).unwrap();
        assert!(config.contains("inherits = \"quick\""), "{config}");
        // The isolated config rides the TOOL slot; nextest's top config slot
        // stays the consumer's. Claiming `--config-file` displaced the
        // repository config, which then reached nextest as a tool config —
        // illegal for any repo defining a plain-named test group.
        assert!(
            argv.iter().any(|arg| arg.starts_with("panoptest:")),
            "{argv:?}"
        );
        assert!(!argv.iter().any(|arg| arg == "--config-file"), "{argv:?}");
        let _ = std::fs::remove_dir_all(cwd);
    }

    /// The staleness guard: an untouched junit file is never parsed as this
    /// run's result — the run falls back to the summary line.
    #[test]
    fn stale_junit_falls_back_to_summary() {
        let dir =
            std::env::temp_dir().join(format!("panoptest-nextest-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let junit = dir.join("junit.xml");
        // A junit file describing a GREEN run, left over from before.
        std::fs::write(&junit, fixture("junit-pass.xml")).unwrap();
        // This run's stderr says one test failed.
        std::fs::write(dir.join("stderr.log"), fixture("summary-fail.txt")).unwrap();

        let prep = Prep {
            junit_path: Some(junit.clone()),
            snapshot: file_sig(&junit),
        };
        match parse(&prep, &dir, Some(100)) {
            ParseOutcome::Tests { counts, source, .. } => {
                assert_eq!(source, TestEvidenceSource::SummaryLine);
                assert_eq!(counts.failed, 1, "the stale green junit must not win");
            }
            other => panic!("{other:?}"),
        }

        // Rewrite the junit (signature changes): now it is this run's file.
        std::fs::write(&junit, fixture("junit-fail.xml")).unwrap();
        match parse(&prep, &dir, Some(100)) {
            ParseOutcome::Tests { source, .. } => {
                assert_eq!(source, TestEvidenceSource::Junit);
            }
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_summary_anywhere_is_unparseable() {
        let dir =
            std::env::temp_dir().join(format!("panoptest-nextest-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stderr.log"), "garbage\n").unwrap();
        std::fs::write(dir.join("stdout.log"), "").unwrap();
        let prep = Prep {
            junit_path: None,
            snapshot: None,
        };
        assert!(matches!(
            parse(&prep, &dir, Some(100)),
            ParseOutcome::Broken(Reason::UnparseableOutput)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Real captures (cargo-nextest 0.9.137, `-j 1`, the first of the
    /// tests failing): fail-fast cancels the rest and the summary reads
    /// `M/N tests run`. Discriminates against the pre-0.5 regex, which
    /// required `N tests run` and read this well-formed summary of a real
    /// failure as unparseable.
    #[test]
    fn a_cancelled_summary_parses_and_counts_what_never_ran() {
        assert_eq!(
            summary_counts("summary-cancelled.txt"),
            TestCounts {
                run: 1,
                passed: 0,
                failed: 1,
                skipped: 0,
                not_run: Some(4),
            }
        );
        // Skipped (filtered-out) tests are not part of N: 4 selected, 1
        // filtered, 3 cancelled — the warning in the capture says 3/4.
        assert_eq!(
            summary_counts("summary-cancelled-skipped.txt"),
            TestCounts {
                run: 1,
                passed: 0,
                failed: 1,
                skipped: 1,
                not_run: Some(3),
            }
        );
    }

    /// The reproduced wrong verdict: `cargo +stable nextest run` is not the
    /// literal `cargo nextest run` prefix, so it gets no isolated junit and
    /// rides the summary path. A fail-fast cancelled failure there read
    /// `instrument_error`/`unparseable_output` — panoptest blaming itself
    /// for a plain test failure. It must read `violated`, naming the test.
    #[test]
    fn a_cancelled_failure_behind_a_toolchain_override_is_violated() {
        use crate::config::Expect;
        use crate::runner::RawResult;
        use crate::test_support::scratch::Scratch;
        use crate::verdict::{VerdictKind, decide};

        let scratch = Scratch::outside_repo("nextest-cancelled-wrapper");
        let run_dir = scratch.path().join("run");
        std::fs::create_dir_all(run_dir.join("artifacts")).unwrap();
        let mut argv: Vec<String> = ["cargo", "+stable", "nextest", "run", "-j", "1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let prep = prepare(&run_dir, scratch.path(), &mut argv, &mut BTreeMap::new()).unwrap();
        assert!(prep.junit_path.is_none(), "no junit is configured here");
        std::fs::write(run_dir.join("stderr.log"), fixture("summary-cancelled.txt")).unwrap();
        std::fs::write(run_dir.join("stdout.log"), "").unwrap();

        let outcome = parse(&prep, &run_dir, Some(100));
        let raw = RawResult {
            tool_exit: Some(100),
            timed_out: false,
            budget_exceeded: false,
            duration_secs: 1.0,
        };
        let verdict = decide(Expect::Pass, &outcome, &raw);
        assert_eq!(verdict.kind, VerdictKind::Violated, "{outcome:?}");
        assert_eq!(verdict.violations, vec!["ff tests::a_fails"]);
        assert_eq!(verdict.counts.tests.unwrap().not_run, Some(4));
    }

    /// On the junit path the report omits cancelled tests outright; the
    /// count comes from the runner's summary on stderr. A run that was not
    /// cancelled carries no `not_run` at all.
    #[test]
    fn the_junit_path_carries_the_reported_cancellation() {
        use crate::test_support::scratch::Scratch;

        let scratch = Scratch::outside_repo("nextest-cancelled-junit");
        let dir = scratch.path();
        let junit = dir.join("junit.xml");
        std::fs::write(&junit, fixture("junit-fail.xml")).unwrap();
        let prep = Prep {
            junit_path: Some(junit),
            snapshot: None,
        };
        std::fs::write(dir.join("stderr.log"), fixture("summary-cancelled.txt")).unwrap();
        match parse(&prep, dir, Some(100)) {
            ParseOutcome::Tests { counts, source, .. } => {
                assert_eq!(source, TestEvidenceSource::Junit);
                assert_eq!(counts.not_run, Some(4));
            }
            other => panic!("{other:?}"),
        }
        std::fs::write(dir.join("stderr.log"), fixture("summary-fail.txt")).unwrap();
        match parse(&prep, dir, Some(100)) {
            ParseOutcome::Tests { counts, .. } => assert_eq!(counts.not_run, None),
            other => panic!("{other:?}"),
        }
    }

    /// The warning alone is enough when no `M/N` summary is in reach.
    #[test]
    fn the_not_run_warning_is_the_fallback() {
        assert_eq!(
            not_run_in(
                "warning: 3/4 tests were not run due to test failure (run with --no-fail-fast)\n"
            ),
            Some(3)
        );
        assert_eq!(
            not_run_in("     Summary [   0.011s] 2 tests run: 1 passed, 1 failed, 0 skipped\n"),
            None
        );
    }

    /// nextest exits 101 when the build fails and 104 when a test binary
    /// fails while listing its tests; neither leaves anything to parse.
    /// Discriminates against the pre-0.5 parser, which ignored the exit
    /// code and reported both as `unparseable_output` — blaming its own
    /// reading for a broken build. The exit wins even over a report that
    /// looks fresh, as the mutants parser's red baseline does.
    #[test]
    fn build_and_listing_failures_are_named_from_the_exit_code() {
        use crate::test_support::scratch::Scratch;

        let scratch = Scratch::outside_repo("nextest-setup-failures");
        let dir = scratch.path();
        std::fs::write(
            dir.join("stderr.log"),
            "error: the package 'x' does not contain this feature: nope\n",
        )
        .unwrap();
        let junit = dir.join("junit.xml");
        std::fs::write(&junit, fixture("junit-pass.xml")).unwrap();
        for prep in [
            Prep {
                junit_path: None,
                snapshot: None,
            },
            Prep {
                junit_path: Some(junit.clone()),
                snapshot: None,
            },
        ] {
            assert!(matches!(
                parse(&prep, dir, Some(101)),
                ParseOutcome::Broken(Reason::BuildFailed)
            ));
            assert!(matches!(
                parse(&prep, dir, Some(104)),
                ParseOutcome::Broken(Reason::ListFailed)
            ));
        }
        // A genuine parse failure keeps its own reason.
        let prep = Prep {
            junit_path: None,
            snapshot: None,
        };
        assert!(matches!(
            parse(&prep, dir, Some(100)),
            ParseOutcome::Broken(Reason::UnparseableOutput)
        ));
    }

    /// A missing cargo-nextest exits 101 like a failed build. cargo's own
    /// error line (real captures, plain and coloured) tells the two apart,
    /// and only at 101; a missing wrapper subcommand is a missing tool too.
    #[test]
    fn missing_cargo_subcommand_reads_tool_missing_not_build_failed() {
        use crate::test_support::scratch::Scratch;

        let scratch = Scratch::outside_repo("nextest-tool-missing");
        let dir = scratch.path();
        let prep = Prep {
            junit_path: None,
            snapshot: None,
        };
        for capture in [
            "no-such-command-nextest.txt",
            // CARGO_TERM_COLOR=always: the line starts with escape codes.
            "no-such-command-nextest-ansi.txt",
            // `cargo mutants` stands in for any wrapper cargo cannot find.
            "no-such-command-mutants.txt",
        ] {
            super::super::write_cargo_capture(dir, capture);
            assert!(
                matches!(
                    parse(&prep, dir, Some(101)),
                    ParseOutcome::Broken(Reason::ToolMissing)
                ),
                "{capture}"
            );
            // The same text under another exit is not cargo's refusal.
            assert!(
                !matches!(
                    parse(&prep, dir, Some(100)),
                    ParseOutcome::Broken(Reason::ToolMissing)
                ),
                "{capture}"
            );
        }
        // A real build failure at 101 stays `build_failed`.
        std::fs::write(dir.join("stderr.log"), "error: could not compile `x`\n").unwrap();
        assert!(matches!(
            parse(&prep, dir, Some(101)),
            ParseOutcome::Broken(Reason::BuildFailed)
        ));
        // A rustup proxy's install progress ahead of cargo's line does not
        // push it out of reach.
        let mut long = "info: downloading component 'rust-std'\n".repeat(400);
        long.push_str("error: no such command: `nextest`\n");
        assert!(long.len() > 4096);
        std::fs::write(dir.join("stderr.log"), long).unwrap();
        assert!(matches!(
            parse(&prep, dir, Some(101)),
            ParseOutcome::Broken(Reason::ToolMissing)
        ));
    }

    /// The profile selector is panoptest's in every spelling; everything
    /// else, and anything after `--`, is the consumer's and kept verbatim.
    #[test]
    fn owned_profile_options_are_stripped_in_every_spelling() {
        let strip = |args: &[&str]| {
            let mut argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            remove_owned_options(&mut argv);
            argv
        };
        assert_eq!(strip(&["-P=c", "-P", "a", "keep"]), ["keep"]);
        assert_eq!(
            strip(&[
                "cargo",
                "nextest",
                "run",
                "-P",
                "a",
                "--locked",
                "--profile=b",
                "-E",
                "x",
                "-P=c",
                "--no-fail-fast",
                "--profile",
                "d",
                "--",
                "-P",
                "e",
            ]),
            [
                "cargo",
                "nextest",
                "run",
                "--locked",
                "-E",
                "x",
                "--no-fail-fast",
                "--",
                "-P",
                "e",
            ]
        );
        // A trailing selector with no value is still the selector.
        assert_eq!(strip(&["run", "--profile"]), ["run"]);
    }

    /// An unrecognised wrapper keeps its argv, and the report is looked up
    /// where the repository's own config puts it: the selected profile
    /// inheriting `default`'s junit path, under CARGO_TARGET_DIR.
    #[test]
    fn an_unrecognized_wrapper_keeps_its_argv_and_finds_the_configured_junit() {
        use crate::test_support::scratch::Scratch;

        let scratch = Scratch::outside_repo("nextest-locate-junit");
        let cwd = scratch.path().join("repo");
        let run_dir = scratch.path().join("run");
        std::fs::create_dir_all(cwd.join(".config")).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(
            cwd.join(".config/nextest.toml"),
            "[profile.default.junit]\npath = \"junit.xml\"\n",
        )
        .unwrap();
        let original: Vec<String> = ["cargo", "xtask", "run", "--profile", "ci"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        let mut argv = original.clone();
        let mut env = BTreeMap::from([(
            "CARGO_TARGET_DIR".to_string(),
            cwd.join("tgt").to_string_lossy().into_owned(),
        )]);
        let prep = prepare(&run_dir, &cwd, &mut argv, &mut env).unwrap();
        assert_eq!(prep.junit_path, Some(cwd.join("tgt/nextest/ci/junit.xml")));
        assert_eq!(prep.snapshot, None);
        assert_eq!(argv, original);
        assert!(!env.contains_key(INTERNAL_NEXTEST_PROFILE_ENV), "{env:?}");
    }

    /// Every count bucket, from nodes: a skipped case is not run, a
    /// failure and an error both fail, and a class-less name stands alone.
    #[test]
    fn junit_counts_every_bucket_and_names_classless_failures() {
        let xml = r#"<testsuites><testsuite name="s">
            <testcase name="ok" classname="c"/>
            <testcase name="skip" classname="c"><skipped/></testcase>
            <testcase name="bad" classname=""><failure/></testcase>
            <testcase name="err" classname="c"><error/></testcase>
        </testsuite></testsuites>"#;
        let Some(ParseOutcome::Tests { counts, failed, .. }) = parse_junit(xml) else {
            panic!("expected Tests");
        };
        assert_eq!(
            counts,
            TestCounts {
                run: 3,
                passed: 1,
                failed: 2,
                skipped: 1,
                not_run: None,
            }
        );
        assert_eq!(failed, ["bad", "c::err"]);
    }

    /// nextest prints its final failure list after the Summary line, so
    /// with dozens of failures the summary sits kilobytes from the end.
    #[test]
    fn a_summary_ahead_of_a_long_failure_list_is_found() {
        use crate::test_support::scratch::Scratch;

        let scratch = Scratch::outside_repo("nextest-long-tail");
        let dir = scratch.path();
        let mut log = String::new();
        for k in 1..=100 {
            log.push_str(&format!(
                "        FAIL [   0.010s] ({k}/100) crate::t{k:03}\n"
            ));
        }
        log.push_str("     Summary [   0.500s] 100 tests run: 0 passed, 100 failed, 0 skipped\n");
        for k in 1..=100 {
            log.push_str(&format!("        FAIL [   0.010s] crate::t{k:03}\n"));
        }
        log.push_str("error: test run failed\n");
        std::fs::write(dir.join("stderr.log"), log).unwrap();
        let ParseOutcome::Tests { counts, failed, .. } = parse_summary_streams(dir) else {
            panic!("expected Tests");
        };
        assert_eq!(
            counts,
            TestCounts {
                run: 100,
                passed: 0,
                failed: 100,
                skipped: 0,
                not_run: None,
            }
        );
        assert_eq!(failed.len(), 100);
    }
}
