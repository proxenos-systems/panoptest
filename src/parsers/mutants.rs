// SPDX-License-Identifier: MIT OR Apache-2.0
//! The cargo-mutants parser.
//!
//! Artifact redirection: `prepare` points CARGO_MUTANTS_OUTPUT into the
//! run's `artifacts/` dir (the tool creates `mutants.out/` inside it —
//! capture-verified). Tool exits that make counts meaningless (4 baseline
//! failed, 5/6 diff problems, 1/70 usage/internal) are decided from the
//! exit code alone, BEFORE touching artifacts, which may be absent or
//! partial in exactly those cases.
//!
//! Counts come from the four `*.txt` files (one human-readable line per
//! mutant — capture-pinned, and the most schema-drift-proof surface the
//! tool offers). `outcomes.json` is deliberately not required: the
//! zero-mutants scenario does not write it (capture-pinned).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::ParseOutcome;
use crate::verdict::{MutantCounts, Reason};

pub struct Prep {
    artifacts: PathBuf,
}

/// Redirect the tool's artifacts into the run dir, so every sweep's
/// evidence lands in the store instead of the consumer's tree.
pub fn prepare(run_dir: &Path, env: &mut BTreeMap<String, String>) -> Prep {
    let artifacts = run_dir.join("artifacts");
    env.insert(
        "CARGO_MUTANTS_OUTPUT".to_string(),
        artifacts.to_string_lossy().into_owned(),
    );
    Prep { artifacts }
}

/// Where a run's `outcomes.json` lands, given the redirect [`prepare`]
/// sets. The metrics ledger reads it for timing only.
pub fn outcomes_path(run_dir: &Path) -> PathBuf {
    run_dir
        .join("artifacts")
        .join("mutants.out")
        .join("outcomes.json")
}

pub fn parse(prep: &Prep, run_dir: &Path, tool_exit: Option<i32>) -> ParseOutcome {
    // cargo itself exits 101 when cargo-mutants is not installed; without
    // this the absent `mutants.out/` would read as `unparseable_output`.
    if super::cargo_subcommand_missing(run_dir, tool_exit) {
        return ParseOutcome::Broken(Reason::ToolMissing);
    }
    match tool_exit {
        Some(4) => return ParseOutcome::Broken(Reason::BaselineFailed),
        Some(5) | Some(6) => return ParseOutcome::Broken(Reason::BadDiff),
        Some(1) | Some(70) => return ParseOutcome::Broken(Reason::ToolError),
        _ => {}
    }
    parse_mutants_dir(&prep.artifacts.join("mutants.out"))
}

/// Parse a `mutants.out`-shaped directory (fixtures feed any path here).
pub fn parse_mutants_dir(dir: &Path) -> ParseOutcome {
    let lines_of = |name: &str| -> Option<Vec<String>> {
        let text = std::fs::read_to_string(dir.join(name)).ok()?;
        Some(
            text.lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string)
                .collect(),
        )
    };
    let (Some(caught), Some(missed), Some(unviable), Some(timeout)) = (
        lines_of("caught.txt"),
        lines_of("missed.txt"),
        lines_of("unviable.txt"),
        lines_of("timeout.txt"),
    ) else {
        return ParseOutcome::Broken(Reason::UnparseableOutput);
    };
    let counts = MutantCounts {
        generated: (caught.len() + missed.len() + unviable.len() + timeout.len()) as u64,
        caught: caught.len() as u64,
        missed: missed.len() as u64,
        unviable: unviable.len() as u64,
        timeout: timeout.len() as u64,
    };
    ParseOutcome::Mutants {
        counts,
        caught,
        missed,
        unviable,
        timed_out: timeout,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Expect;
    use crate::runner::RawResult;
    use crate::verdict::{VerdictKind, decide};

    fn fixture_dir(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/mutants")
            .join(name)
    }

    fn raw(tool_exit: Option<i32>) -> RawResult {
        RawResult {
            tool_exit,
            timed_out: false,
            budget_exceeded: false,
            duration_secs: 1.0,
        }
    }

    #[test]
    fn all_caught_capture_decides_met() {
        let outcome = parse_mutants_dir(&fixture_dir("all-caught"));
        let ParseOutcome::Mutants { counts, .. } = &outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(counts.generated, 7);
        assert_eq!(counts.caught, 7);
        let verdict = decide(Expect::AllCaught, &outcome, &raw(Some(0)));
        assert_eq!(verdict.kind, VerdictKind::Met);
    }

    #[test]
    fn missed_capture_decides_violated_with_the_mutant_lines() {
        let outcome = parse_mutants_dir(&fixture_dir("missed"));
        let ParseOutcome::Mutants { counts, missed, .. } = &outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(counts.missed, 7);
        assert!(missed[0].contains("src/lib.rs"), "{missed:?}");
        let verdict = decide(Expect::AllCaught, &outcome, &raw(Some(2)));
        assert_eq!(verdict.kind, VerdictKind::Violated);
        assert_eq!(verdict.violations.len(), 7);
    }

    /// A finished sweep with a timed-out mutant: the reading is
    /// `mutant_timeout`, and the record still pages the missed mutant and
    /// the timed-out one through the violations sidecar `get_violations`
    /// reads. On the pre-0.5 code the page was empty.
    #[test]
    fn timeout_capture_keeps_its_names_in_the_paged_sidecar() {
        use crate::store::{RunRecord, RunTarget, Store};
        use crate::test_support::scratch::Scratch;
        use crate::verdict::Reason;

        let outcome = parse_mutants_dir(&fixture_dir("timeout"));
        let verdict = decide(Expect::AllCaught, &outcome, &raw(Some(3)));
        assert_eq!(verdict.kind, VerdictKind::InstrumentError);
        assert_eq!(verdict.reason, Some(Reason::MutantTimeout));
        let counts = verdict.counts.mutants.unwrap();
        assert_eq!((counts.missed, counts.timeout), (1, 1));

        let scratch = Scratch::outside_repo("mutants-timeout-sidecar");
        let store = Store::open(scratch.path());
        let (run_id, _) = store.allocate_run_dir().unwrap();
        store
            .write_record(&RunRecord {
                schema: 1,
                run_id: run_id.clone(),
                parent_run_id: None,
                target: RunTarget::Suite {
                    name: "mutants".to_string(),
                    argv: vec!["cargo".to_string(), "mutants".to_string()],
                    cwd: ".".to_string(),
                    env_names: Vec::new(),
                },
                context: None,
                started: crate::store::now_rfc3339(),
                finished: Some(crate::store::now_rfc3339()),
                duration_secs: Some(1.0),
                tool_exit: Some(3),
                verdict: Some(verdict),
            })
            .unwrap();
        let page = store.read_violations_page(&run_id, 0, 10, 4096).unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(
            page.items,
            [
                "src/lib.rs:9:5: replace is_even -> bool with false",
                "timeout: src/lib.rs:14:9: replace += with *= in count_up",
            ]
        );
    }

    /// Honesty test 4 (fixture level): the tool exits 0 having generated
    /// nothing; the counts expose it.
    #[test]
    fn zero_mutants_capture_decides_instrument_error() {
        let outcome = parse_mutants_dir(&fixture_dir("zero-mutants"));
        let verdict = decide(Expect::AllCaught, &outcome, &raw(Some(0)));
        assert_eq!(verdict.kind, VerdictKind::InstrumentError);
        assert_eq!(verdict.reason, Some(crate::verdict::Reason::ZeroMutants));
    }

    /// Honesty test 3 (fixture level): exit 4 is decided before artifacts
    /// are touched — even a directory full of green-looking files cannot
    /// override a red baseline.
    #[test]
    fn baseline_red_exit_wins_over_any_artifacts() {
        // An empty run dir: no stored stream for the cargo check to read.
        let scratch = crate::test_support::scratch::Scratch::outside_repo("mutants-exit-codes");
        let prep = Prep {
            artifacts: fixture_dir("all-caught"),
        };
        assert!(matches!(
            parse(&prep, scratch.path(), Some(4)),
            ParseOutcome::Broken(Reason::BaselineFailed)
        ));
    }

    #[test]
    fn diff_and_tool_exits_map_to_their_reasons() {
        // An empty run dir: no stored stream for the cargo check to read.
        let scratch = crate::test_support::scratch::Scratch::outside_repo("mutants-exit-codes");
        let prep = Prep {
            artifacts: fixture_dir("all-caught"),
        };
        for exit in [5, 6] {
            assert!(matches!(
                parse(&prep, scratch.path(), Some(exit)),
                ParseOutcome::Broken(Reason::BadDiff)
            ));
        }
        for exit in [1, 70] {
            assert!(matches!(
                parse(&prep, scratch.path(), Some(exit)),
                ParseOutcome::Broken(Reason::ToolError)
            ));
        }
    }

    #[test]
    fn missing_artifacts_are_unparseable() {
        assert!(matches!(
            parse_mutants_dir(&fixture_dir("no-such-scenario")),
            ParseOutcome::Broken(Reason::UnparseableOutput)
        ));
    }

    #[test]
    fn prepare_injects_the_artifact_redirect() {
        let mut env = BTreeMap::new();
        let run_dir = Path::new("/runs/x");
        let _prep = prepare(run_dir, &mut env);
        let value = env.get("CARGO_MUTANTS_OUTPUT").unwrap();
        assert!(value.ends_with("artifacts"), "{value}");
    }

    /// cargo exits 101 when cargo-mutants is not installed and writes no
    /// `mutants.out/`: that reads `tool_missing`, not `unparseable_output`.
    #[test]
    fn missing_cargo_mutants_reads_tool_missing() {
        use crate::test_support::scratch::Scratch;

        let scratch = Scratch::outside_repo("mutants-tool-missing");
        let dir = scratch.path();
        super::super::write_cargo_capture(dir, "no-such-command-mutants.txt");
        let prep = Prep {
            artifacts: dir.join("artifacts"),
        };
        assert!(matches!(
            parse(&prep, dir, Some(101)),
            ParseOutcome::Broken(Reason::ToolMissing)
        ));
        std::fs::write(dir.join("stderr.log"), "error: could not compile\n").unwrap();
        assert!(matches!(
            parse(&prep, dir, Some(101)),
            ParseOutcome::Broken(Reason::UnparseableOutput)
        ));
    }

    /// `generated` counts every outcome file. The captures have no
    /// unviable mutant, so distinct non-zero counts in all four files are
    /// built here (synthetic, in the captures' one-line-per-mutant format).
    #[test]
    fn generated_sums_all_four_outcomes() {
        use crate::test_support::scratch::Scratch;

        let scratch = Scratch::outside_repo("mutants-generated-sum");
        let dir = scratch.path();
        for (file, lines) in [
            ("caught.txt", 1),
            ("missed.txt", 1),
            ("unviable.txt", 2),
            ("timeout.txt", 1),
        ] {
            let text: String = (0..lines)
                .map(|i| format!("src/lib.rs:{i}:1: replace f with g\n"))
                .collect();
            std::fs::write(dir.join(file), text).unwrap();
        }
        let ParseOutcome::Mutants {
            counts, unviable, ..
        } = parse_mutants_dir(dir)
        else {
            panic!("expected Mutants");
        };
        assert_eq!(counts.generated, 5);
        assert_eq!(counts.unviable, 2);
        // The lines themselves are kept, in file order, for the ledger's
        // per-file counts.
        assert_eq!(
            unviable,
            [
                "src/lib.rs:0:1: replace f with g",
                "src/lib.rs:1:1: replace f with g"
            ]
        );
    }
}
