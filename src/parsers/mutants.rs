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

pub fn parse(prep: &Prep, tool_exit: Option<i32>) -> ParseOutcome {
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
    ParseOutcome::Mutants { counts, missed }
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
        let ParseOutcome::Mutants { counts, missed } = &outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(counts.missed, 7);
        assert!(missed[0].contains("src/lib.rs"), "{missed:?}");
        let verdict = decide(Expect::AllCaught, &outcome, &raw(Some(2)));
        assert_eq!(verdict.kind, VerdictKind::Violated);
        assert_eq!(verdict.violations.len(), 7);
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
        let prep = Prep {
            artifacts: fixture_dir("all-caught"),
        };
        assert!(matches!(
            parse(&prep, Some(4)),
            ParseOutcome::Broken(Reason::BaselineFailed)
        ));
    }

    #[test]
    fn diff_and_tool_exits_map_to_their_reasons() {
        let prep = Prep {
            artifacts: fixture_dir("all-caught"),
        };
        for exit in [5, 6] {
            assert!(matches!(
                parse(&prep, Some(exit)),
                ParseOutcome::Broken(Reason::BadDiff)
            ));
        }
        for exit in [1, 70] {
            assert!(matches!(
                parse(&prep, Some(exit)),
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
}
