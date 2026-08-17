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
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use regex::Regex;

use super::{ParseOutcome, TestEvidenceSource};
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
    let mut kept = Vec::with_capacity(argv.len());
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        if arg == "--" {
            kept.extend_from_slice(&argv[index..]);
            break;
        } else if matches!(arg.as_str(), "-P" | "--profile") {
            index += 2;
        } else if arg.starts_with("-P=") || arg.starts_with("--profile=") {
            index += 1;
        } else {
            kept.push(arg.clone());
            index += 1;
        }
    }
    *argv = kept;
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

pub fn parse(prep: &Prep, run_dir: &Path) -> ParseOutcome {
    if let Some(path) = &prep.junit_path
        && let Some(now) = file_sig(path)
        // Fresh iff the signature changed across the run (or the file newly
        // exists). An unchanged signature means this run never wrote it.
        && prep.snapshot != Some(now)
        && let Ok(text) = std::fs::read_to_string(path)
        && let Some(outcome) = parse_junit(&text)
    {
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

fn summary_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^\s*Summary\s+\[[^\]]*\]\s+(\d+) tests? run: (\d+) passed(?: \([^)]*\))?(?:, (\d+) failed(?: \([^)]*\))?)?, (\d+) skipped\r?$",
        )
        .expect("summary regex compiles")
    })
}

fn fail_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*FAIL \[[^\]]*\]\s+(?:\(\d+/\d+\)\s+)?(.+?)\r?$")
            .expect("fail-line regex compiles")
    })
}

fn strip_ansi(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("ansi regex compiles"));
    re.replace_all(text, "").into_owned()
}

fn read_tail(path: &Path, max: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max {
        file.seek(SeekFrom::Start(len - max)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Parse one stripped stream tail; the LAST Summary match wins (test output
/// could theoretically embed the word; the real summary is terminal).
fn parse_summary_text(text: &str) -> Option<ParseOutcome> {
    let m = summary_re().captures_iter(text).last()?;
    let num = |i: usize| m.get(i).map_or(0, |g| g.as_str().parse().unwrap_or(0));
    let counts = TestCounts {
        run: num(1),
        passed: num(2),
        failed: num(3), // clause absent when zero (capture-pinned)
        skipped: num(4),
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
                skipped: 0
            }
        );
        assert_eq!(
            summary_counts("summary-fail.txt"),
            TestCounts {
                run: 2,
                passed: 1,
                failed: 1,
                skipped: 0
            }
        );
        // The founding shape: 0 tests run still yields a Summary line.
        assert_eq!(
            summary_counts("summary-zero.txt"),
            TestCounts {
                run: 0,
                passed: 0,
                failed: 0,
                skipped: 2
            }
        );
        // Singular "1 test run"; filtered-out tests count as skipped.
        assert_eq!(
            summary_counts("summary-single.txt"),
            TestCounts {
                run: 1,
                passed: 1,
                failed: 0,
                skipped: 1
            }
        );
        // ANSI-colored output parses after stripping.
        assert_eq!(
            summary_counts("summary-pass-ansi.txt"),
            TestCounts {
                run: 2,
                passed: 2,
                failed: 0,
                skipped: 0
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
            }
            other => panic!("{other:?}"),
        }
        match parse_junit(&fixture("junit-fail.xml")) {
            Some(ParseOutcome::Tests { counts, failed, .. }) => {
                assert_eq!(counts.run, 2);
                assert_eq!(counts.failed, 1);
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
    fn prepare_locates_and_parse_uses_a_fresh_junit() {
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
        match parse(&prep, &run_dir) {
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
        match parse(&prep, &dir) {
            ParseOutcome::Tests { counts, source, .. } => {
                assert_eq!(source, TestEvidenceSource::SummaryLine);
                assert_eq!(counts.failed, 1, "the stale green junit must not win");
            }
            other => panic!("{other:?}"),
        }

        // Rewrite the junit (signature changes): now it is this run's file.
        std::fs::write(&junit, fixture("junit-fail.xml")).unwrap();
        match parse(&prep, &dir) {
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
            parse(&prep, &dir),
            ParseOutcome::Broken(Reason::UnparseableOutput)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
