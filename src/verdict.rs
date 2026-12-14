// SPDX-License-Identifier: MIT OR Apache-2.0
//! The verdict data model: what a run resolves to, with structural evidence.
//! The decision engine (`decide`) lands with the expectation semantics; this
//! module owns the shapes that persist in `meta.json` and serialize to
//! `--json` (and, in M3, the MCP facade — one source of truth).

use serde::{Deserialize, Serialize};

use crate::config::Expect;
use crate::exit;
use crate::parsers::{ParseOutcome, TestEvidenceSource};
use crate::runner::RawResult;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Met,
    Violated,
    InstrumentError,
}

/// Why no trustworthy verdict was produced. Attached only to
/// `InstrumentError`; the string forms are contract (agents read them).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The run selected and executed zero tests — the founding incident.
    ZeroSelected,
    /// The mutation run generated zero mutants.
    ZeroMutants,
    /// The mutation baseline (unmutated tree) already fails.
    BaselineFailed,
    /// An --in-diff input did not match the tree or was invalid.
    BadDiff,
    /// The wall-clock cap elapsed and the tool was killed.
    Timeout,
    /// cargo-mutants reported one or more timeout-classified mutants.
    MutantTimeout,
    /// The tool could not be started at all.
    SpawnFailed,
    /// The tool ran but its output could not be understood.
    UnparseableOutput,
    /// The tool crashed, was killed externally, or contradicted itself.
    ToolError,
    /// The run ended without a verdict being recorded (read-time state).
    Interrupted,
    /// A member of a gate ended in an instrument error.
    MemberInstrumentError,
    /// The test runner reported that the build failed (nextest exit 101):
    /// nothing was tested. A fact about the suite's build, not about
    /// panoptest's reading of the tool.
    BuildFailed,
    /// The test runner could not list the tests (nextest exit 104: a test
    /// binary failed when asked for its tests), so none were run.
    ListFailed,
    /// The run wrote more into its run directory than the suite's opt-in
    /// `artifact_budget` allows, and was killed. Like a timeout, a killed
    /// run's artifacts may be half-written: nothing is parsed.
    ArtifactBudgetExceeded,
    /// cargo has no such subcommand (`error: no such command`, exit 101):
    /// the suite's tool — cargo-nextest or cargo-mutants — is not
    /// installed where the run looked, so nothing was built or tested.
    ToolMissing,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::ZeroSelected => "zero_selected",
            Reason::ZeroMutants => "zero_mutants",
            Reason::BaselineFailed => "baseline_failed",
            Reason::BadDiff => "bad_diff",
            Reason::Timeout => "timeout",
            Reason::MutantTimeout => "mutant_timeout",
            Reason::SpawnFailed => "spawn_failed",
            Reason::UnparseableOutput => "unparseable_output",
            Reason::ToolError => "tool_error",
            Reason::Interrupted => "interrupted",
            Reason::MemberInstrumentError => "member_instrument_error",
            Reason::BuildFailed => "build_failed",
            Reason::ListFailed => "list_failed",
            Reason::ArtifactBudgetExceeded => "artifact_budget_exceeded",
            Reason::ToolMissing => "tool_missing",
        }
    }
}

/// How much the verdict's evidence proves. `Weak` (the generic parser: exit
/// code only, no proof of selection) is always printed as such.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Strong,
    Weak,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCounts {
    pub run: u64,
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
    /// Selected tests the runner never started because it cancelled the
    /// run (nextest's fail-fast default stops scheduling after the first
    /// failure). Present only when the runner reported a cancellation, so
    /// a partial count cannot be mistaken for a census of the suite; absent
    /// means none was reported, not that none happened on an older record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_run: Option<u64>,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutantCounts {
    pub generated: u64,
    pub caught: u64,
    pub missed: u64,
    pub unviable: u64,
    pub timeout: u64,
}

/// Structural counts for either run kind.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<TestCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mutants: Option<MutantCounts>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub kind: VerdictKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    pub evidence: Evidence,
    #[serde(default)]
    pub counts: Counts,
    /// Number of entries in the immutable `violations.jsonl` sidecar.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub violations_total: u64,
    /// In-memory violation details. The store writes the full list to the
    /// sidecar, bounds the `meta.json` preview, and hydrates explicit full
    /// views from the sidecar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Verdict {
    /// The frozen CLI exit code this verdict maps to.
    pub fn exit_code(&self) -> u8 {
        match self.kind {
            VerdictKind::Met => exit::EXPECTATION_MET,
            VerdictKind::Violated => exit::EXPECTATION_VIOLATED,
            VerdictKind::InstrumentError => exit::INSTRUMENT_ERROR,
        }
    }
}

fn make(
    kind: VerdictKind,
    reason: Option<Reason>,
    evidence: Evidence,
    counts: Counts,
    violations: Vec<String>,
) -> Verdict {
    Verdict {
        kind,
        reason,
        evidence,
        counts,
        violations_total: violations.len() as u64,
        violations,
    }
}

fn broken(reason: Reason, evidence: Evidence, counts: Counts) -> Verdict {
    make(
        VerdictKind::InstrumentError,
        Some(reason),
        evidence,
        counts,
        Vec::new(),
    )
}

/// Prefix marking a timed-out mutant among a `mutant_timeout` record's
/// violations. Missed lines stay verbatim — byte-identical to a violated
/// run's — and each timed-out line says what it is, so a page read out of
/// context is never ambiguous.
pub const TIMED_OUT_PREFIX: &str = "timeout: ";

/// The evidence a `mutant_timeout` reading still holds: the missed mutants
/// (verbatim, first) and then the timed-out ones (prefixed). The reading
/// stays an instrument error — a timed-out mutant has no verdict, so no
/// all-caught claim can be made — but the counts are complete, and an
/// instrument error that discarded the names it had already measured would
/// send every reader to stdout for them.
fn timeout_evidence(missed: &[String], timed_out: &[String]) -> Vec<String> {
    missed
        .iter()
        .cloned()
        .chain(
            timed_out
                .iter()
                .map(|line| format!("{TIMED_OUT_PREFIX}{line}")),
        )
        .collect()
}

/// The frozen expectation semantics (docs/design/kickoff-v0.md, "FROZEN —
/// verdicts and exit codes"): map what the parser proved and what the
/// process did onto a three-valued verdict. Disagreement between counts and
/// the tool's own exit code is an instrument error, never resolved by
/// trusting one side.
pub fn decide(expect: Expect, outcome: &ParseOutcome, raw: &RawResult) -> Verdict {
    let evidence = match outcome {
        ParseOutcome::Weak => Evidence::Weak,
        _ => Evidence::Strong,
    };
    // The cap short-circuit: a killed run's artifacts may be half-written,
    // so no parse outcome can override it. (The pipeline already skips the
    // parser on timeout; this guard makes the engine safe on its own.)
    if raw.timed_out {
        return broken(Reason::Timeout, evidence, Counts::default());
    }
    if raw.budget_exceeded {
        return broken(Reason::ArtifactBudgetExceeded, evidence, Counts::default());
    }
    match (expect, outcome) {
        (_, ParseOutcome::Broken(reason)) => broken(*reason, evidence, Counts::default()),

        (
            Expect::Pass,
            ParseOutcome::Tests {
                counts,
                failed,
                source,
            },
        ) => {
            let c = Counts {
                tests: Some(*counts),
                mutants: None,
            };
            if !exit_agrees(*source, *counts, raw.tool_exit) {
                broken(Reason::ToolError, evidence, c)
            } else if counts.run == 0 {
                broken(Reason::ZeroSelected, evidence, c)
            } else if counts.failed > 0 {
                make(VerdictKind::Violated, None, evidence, c, failed.clone())
            } else {
                // Agreement already proved the clean run exited 0.
                make(VerdictKind::Met, None, evidence, c, Vec::new())
            }
        }

        (Expect::Fail, ParseOutcome::Tests { counts, source, .. }) => {
            let c = Counts {
                tests: Some(*counts),
                mutants: None,
            };
            if !exit_agrees(*source, *counts, raw.tool_exit) {
                broken(Reason::ToolError, evidence, c)
            } else if counts.run == 0 {
                // The discriminate contract's founding hazard: a filter that
                // matched nothing must never read as anything but an
                // instrument error.
                broken(Reason::ZeroSelected, evidence, c)
            } else if counts.failed >= 1 {
                make(VerdictKind::Met, None, evidence, c, Vec::new())
            } else {
                make(VerdictKind::Violated, None, evidence, c, Vec::new())
            }
        }

        (
            Expect::AllCaught,
            ParseOutcome::Mutants {
                counts,
                missed,
                timed_out,
                ..
            },
        ) => {
            let c = Counts {
                tests: None,
                mutants: Some(*counts),
            };
            if counts.generated == 0 {
                return broken(Reason::ZeroMutants, evidence, c);
            }
            // The tool's exit and artifact counts must agree: 2 means
            // missed mutants, 3 means incomplete timeout evidence, and 0
            // means neither class was observed.
            match raw.tool_exit {
                Some(2) if counts.missed > 0 => {
                    make(VerdictKind::Violated, None, evidence, c, missed.clone())
                }
                Some(3) if counts.timeout > 0 => make(
                    VerdictKind::InstrumentError,
                    Some(Reason::MutantTimeout),
                    evidence,
                    c,
                    timeout_evidence(missed, timed_out),
                ),
                Some(0) if counts.missed == 0 && counts.timeout == 0 => {
                    make(VerdictKind::Met, None, evidence, c, Vec::new())
                }
                _ => broken(Reason::ToolError, evidence, c),
            }
        }

        (Expect::Pass, ParseOutcome::Weak) => match raw.tool_exit {
            Some(0) => make(
                VerdictKind::Met,
                None,
                evidence,
                Counts::default(),
                Vec::new(),
            ),
            Some(_) => make(
                VerdictKind::Violated,
                None,
                evidence,
                Counts::default(),
                Vec::new(),
            ),
            None => broken(Reason::ToolError, evidence, Counts::default()),
        },

        // Refused at config load (expect=fail x generic, all-caught x
        // non-mutants, mutants x non-all-caught). Reaching one means the
        // instrument itself is broken — never guess a verdict.
        (Expect::Fail | Expect::AllCaught, ParseOutcome::Weak)
        | (_, ParseOutcome::Mutants { .. })
        | (Expect::AllCaught, ParseOutcome::Tests { .. }) => {
            broken(Reason::ToolError, evidence, Counts::default())
        }
    }
}

/// Validate the process exit against the structural counts before either
/// expectation is allowed to interpret the result, by the rule of whoever
/// produced the counts.
fn exit_agrees(source: TestEvidenceSource, counts: TestCounts, tool_exit: Option<i32>) -> bool {
    match source {
        TestEvidenceSource::Junit | TestEvidenceSource::SummaryLine => {
            nextest_exit_agrees(counts, tool_exit)
        }
        TestEvidenceSource::Declared => declared_exit_agrees(counts, tool_exit),
    }
}

/// nextest's documented exits: 0 clean, 4 nothing selected, 100 failures.
fn nextest_exit_agrees(counts: TestCounts, tool_exit: Option<i32>) -> bool {
    match tool_exit {
        Some(0) => counts.failed == 0,
        Some(4) => counts.run == 0 && counts.failed == 0,
        Some(100) => counts.run > 0 && counts.failed > 0,
        _ => false,
    }
}

/// A declared suite's command exits the way a test runner does: 0 when no
/// test failed, any other code when one did. A run of no tests agrees with
/// any exit code, since runners commonly exit non-zero on an empty
/// selection (pytest 5, nextest 4): it reads `zero_selected`. A run killed
/// by a signal has no exit to agree with.
fn declared_exit_agrees(counts: TestCounts, tool_exit: Option<i32>) -> bool {
    match tool_exit {
        Some(0) => counts.failed == 0,
        Some(_) => counts.failed > 0 || counts.run == 0,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_serialize_to_the_contract_strings() {
        // The JSON vocabulary is agent-facing contract (user-decided
        // 2026-08-16: documentation-exact English, not Greek).
        assert_eq!(
            serde_json::to_string(&VerdictKind::InstrumentError).unwrap(),
            "\"instrument_error\""
        );
        assert_eq!(
            serde_json::to_string(&Reason::ZeroSelected).unwrap(),
            "\"zero_selected\""
        );
        assert_eq!(serde_json::to_string(&Evidence::Weak).unwrap(), "\"weak\"");
        // `as_str` and the serialized form are one vocabulary.
        for reason in [
            Reason::BuildFailed,
            Reason::ListFailed,
            Reason::ArtifactBudgetExceeded,
            Reason::ToolMissing,
        ] {
            assert_eq!(
                serde_json::to_string(&reason).unwrap(),
                format!("\"{}\"", reason.as_str())
            );
        }
        assert_eq!(Reason::BuildFailed.as_str(), "build_failed");
        assert_eq!(Reason::ListFailed.as_str(), "list_failed");
        assert_eq!(
            Reason::ArtifactBudgetExceeded.as_str(),
            "artifact_budget_exceeded"
        );
        assert_eq!(Reason::ToolMissing.as_str(), "tool_missing");
    }

    #[test]
    fn verdict_kind_maps_to_frozen_exit_codes() {
        let v = |kind| Verdict {
            kind,
            reason: None,
            evidence: Evidence::Strong,
            counts: Counts::default(),
            violations_total: 0,
            violations: Vec::new(),
        };
        assert_eq!(v(VerdictKind::Met).exit_code(), 0);
        assert_eq!(v(VerdictKind::Violated).exit_code(), 2);
        assert_eq!(v(VerdictKind::InstrumentError).exit_code(), 4);
        let json = serde_json::to_value(v(VerdictKind::Met)).unwrap();
        assert!(json.get("violations_total").is_none());
    }

    // ---- the decide() table -------------------------------------------------

    fn raw(tool_exit: Option<i32>, timed_out: bool) -> RawResult {
        RawResult {
            tool_exit,
            timed_out,
            budget_exceeded: false,
            duration_secs: 1.0,
        }
    }

    fn tests_outcome(run: u64, failed: u64, names: &[&str]) -> ParseOutcome {
        ParseOutcome::Tests {
            counts: TestCounts {
                run,
                passed: run - failed,
                failed,
                skipped: 0,
                not_run: None,
            },
            failed: names.iter().map(|s| s.to_string()).collect(),
            source: TestEvidenceSource::Junit,
        }
    }

    fn mutants_outcome(caught: u64, missed: u64, unviable: u64, timeout: u64) -> ParseOutcome {
        ParseOutcome::Mutants {
            counts: MutantCounts {
                generated: caught + missed + unviable + timeout,
                caught,
                missed,
                unviable,
                timeout,
            },
            caught: (0..caught)
                .map(|i| format!("src/lib.rs:{i}: caught mutant"))
                .collect(),
            missed: (0..missed)
                .map(|i| format!("src/lib.rs:{i}: mutant"))
                .collect(),
            unviable: (0..unviable)
                .map(|i| format!("src/lib.rs:{i}: unviable mutant"))
                .collect(),
            timed_out: (0..timeout)
                .map(|i| format!("src/slow.rs:{i}: mutant"))
                .collect(),
        }
    }

    fn kind_reason(v: &Verdict) -> (VerdictKind, Option<Reason>) {
        (v.kind, v.reason)
    }

    /// Honesty test 1 (unit): zero executed is an instrument error under
    /// BOTH expectations — never Met, never Violated. The founding
    /// regression: nextest exits non-zero on "0 tests run", byte-identical
    /// to a failure for anything checking only the exit code.
    #[test]
    fn zero_executed_is_instrument_error_under_both_expects() {
        for expect in [Expect::Pass, Expect::Fail] {
            let v = decide(expect, &tests_outcome(0, 0, &[]), &raw(Some(4), false));
            assert_eq!(
                kind_reason(&v),
                (VerdictKind::InstrumentError, Some(Reason::ZeroSelected)),
                "{expect:?}"
            );
        }
    }

    /// Honesty test 2 (unit): a passing suite under expect="fail" is a
    /// VIOLATED contract (the instrument worked; the expectation did not
    /// hold) — distinct from an instrument error.
    #[test]
    fn expect_fail_on_passing_run_is_violated() {
        let v = decide(
            Expect::Fail,
            &tests_outcome(10, 0, &[]),
            &raw(Some(0), false),
        );
        assert_eq!(kind_reason(&v), (VerdictKind::Violated, None));
        assert_eq!(v.evidence, Evidence::Strong);
    }

    #[test]
    fn expect_fail_with_observed_failure_is_met() {
        let v = decide(
            Expect::Fail,
            &tests_outcome(10, 2, &[]),
            &raw(Some(100), false),
        );
        assert_eq!(kind_reason(&v), (VerdictKind::Met, None));
    }

    #[test]
    fn expect_pass_table() {
        // Failures => Violated, carrying the names.
        let v = decide(
            Expect::Pass,
            &tests_outcome(10, 2, &["a::b", "c::d"]),
            &raw(Some(100), false),
        );
        assert_eq!(kind_reason(&v), (VerdictKind::Violated, None));
        assert_eq!(v.violations, vec!["a::b", "c::d"]);
        // Clean run => Met.
        let v = decide(
            Expect::Pass,
            &tests_outcome(10, 0, &[]),
            &raw(Some(0), false),
        );
        assert_eq!(kind_reason(&v), (VerdictKind::Met, None));
        // Counts say clean but the tool did not exit 0: self-contradiction.
        let v = decide(
            Expect::Pass,
            &tests_outcome(10, 0, &[]),
            &raw(Some(100), false),
        );
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::ToolError))
        );
    }

    #[test]
    fn nextest_counts_must_match_its_exact_exit_vocabulary() {
        let structurally_impossible = ParseOutcome::Tests {
            counts: TestCounts {
                run: 0,
                passed: 0,
                failed: 1,
                skipped: 0,
                not_run: None,
            },
            failed: vec!["impossible".to_string()],
            source: TestEvidenceSource::Junit,
        };
        for (outcome, tool_exit) in [
            (tests_outcome(10, 0, &[]), Some(4)),
            (tests_outcome(10, 1, &["failed"]), Some(1)),
            (tests_outcome(10, 1, &["failed"]), Some(0)),
            (tests_outcome(0, 0, &[]), Some(100)),
            (structurally_impossible, Some(100)),
            (tests_outcome(10, 0, &[]), None),
        ] {
            let verdict = decide(Expect::Pass, &outcome, &raw(tool_exit, false));
            assert_eq!(
                kind_reason(&verdict),
                (VerdictKind::InstrumentError, Some(Reason::ToolError)),
                "exit {tool_exit:?}"
            );
        }
        for exit in [Some(0), Some(4)] {
            let verdict = decide(Expect::Pass, &tests_outcome(0, 0, &[]), &raw(exit, false));
            assert_eq!(verdict.reason, Some(Reason::ZeroSelected));
        }
    }

    /// A timed-out run measured nothing, no matter how green its
    /// half-written artifacts look.
    #[test]
    fn timeout_overrides_any_parse_outcome() {
        let v = decide(Expect::Pass, &tests_outcome(10, 0, &[]), &raw(None, true));
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::Timeout))
        );
        let v = decide(
            Expect::AllCaught,
            &mutants_outcome(5, 0, 0, 0),
            &raw(None, true),
        );
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::Timeout))
        );
    }

    /// A run killed for outgrowing its budget measured nothing, however
    /// its half-written artifacts parse.
    #[test]
    fn budget_kill_overrides_any_parse_outcome() {
        let mut killed = raw(None, false);
        killed.budget_exceeded = true;
        let v = decide(Expect::AllCaught, &mutants_outcome(5, 0, 0, 0), &killed);
        assert_eq!(
            kind_reason(&v),
            (
                VerdictKind::InstrumentError,
                Some(Reason::ArtifactBudgetExceeded)
            )
        );
    }

    /// Honesty test 4 (unit): zero mutants generated is an instrument error
    /// even though the tool itself exits 0.
    #[test]
    fn zero_mutants_is_instrument_error_despite_tool_exit_0() {
        let v = decide(
            Expect::AllCaught,
            &mutants_outcome(0, 0, 0, 0),
            &raw(Some(0), false),
        );
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::ZeroMutants))
        );
    }

    #[test]
    fn all_caught_table() {
        // Missed mutants + tool exit 2 => Violated with the missed lines.
        let v = decide(
            Expect::AllCaught,
            &mutants_outcome(3, 2, 1, 0),
            &raw(Some(2), false),
        );
        assert_eq!(kind_reason(&v), (VerdictKind::Violated, None));
        assert_eq!(v.violations.len(), 2);
        // All caught => Met; unviable never affects the verdict.
        let v = decide(
            Expect::AllCaught,
            &mutants_outcome(5, 0, 2, 0),
            &raw(Some(0), false),
        );
        assert_eq!(kind_reason(&v), (VerdictKind::Met, None));
        // Timeout-classified mutants make the measurement incomplete.
        let v = decide(
            Expect::AllCaught,
            &mutants_outcome(4, 0, 0, 2),
            &raw(Some(3), false),
        );
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::MutantTimeout))
        );
    }

    /// A timed-out mutant keeps the reading an instrument error, but the
    /// evidence the run did gather stays on the record: the missed mutants
    /// verbatim, then the timed-out ones, each marked. Discriminates against
    /// the pre-0.5 path, which built the verdict with no violations at all,
    /// so `get_violations` returned nothing for a run with known survivors.
    #[test]
    fn mutant_timeout_keeps_the_missed_and_timed_out_names() {
        let v = decide(
            Expect::AllCaught,
            &mutants_outcome(5, 2, 0, 1),
            &raw(Some(3), false),
        );
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::MutantTimeout))
        );
        assert_eq!(
            v.violations,
            [
                "src/lib.rs:0: mutant",
                "src/lib.rs:1: mutant",
                "timeout: src/slow.rs:0: mutant",
            ]
        );
        assert_eq!(v.violations_total, 3);
        assert_eq!(v.counts.mutants.unwrap().missed, 2);
    }

    /// Counts and the tool's own exit code must agree; disagreement is never
    /// resolved by trusting one side.
    #[test]
    fn all_caught_count_exit_disagreement_is_instrument_error() {
        let cases: [(ParseOutcome, Option<i32>); 5] = [
            (mutants_outcome(5, 0, 0, 0), Some(2)), // exit says missed, counts say none
            (mutants_outcome(3, 2, 0, 0), Some(0)), // exit says clean, counts say missed
            (mutants_outcome(5, 0, 0, 0), None),    // killed by a signal
            (mutants_outcome(5, 0, 0, 0), Some(4)), // baseline-red exit with counts present
            (mutants_outcome(5, 0, 0, 0), Some(3)), // timeout exit without timeout counts
        ];
        for (outcome, exit) in cases {
            let v = decide(Expect::AllCaught, &outcome, &raw(exit, false));
            assert_eq!(
                kind_reason(&v),
                (VerdictKind::InstrumentError, Some(Reason::ToolError)),
                "{exit:?}"
            );
        }
    }

    fn declared_outcome(run: u64, failed: u64) -> ParseOutcome {
        ParseOutcome::Tests {
            counts: TestCounts {
                run,
                passed: run - failed,
                failed,
                skipped: 0,
                not_run: None,
            },
            failed: Vec::new(),
            source: TestEvidenceSource::Declared,
        }
    }

    /// Declared counts, every combination of expectation, exit and counts
    /// up to 3 tests, against an oracle written from the README contract
    /// rather than from `decide`: an exit that disagrees with the counts
    /// (0 with a failure, non-zero with tests run and none failed, or none
    /// at all) is `tool_error`; an agreeing run of nothing is
    /// `zero_selected`, whatever its exit code; only
    /// then do the counts judge the expectation. The evidence is strong
    /// and the counts are on the record whatever the reading.
    #[test]
    fn declared_counts_property_grid() {
        let exits = [
            None,
            Some(0),
            Some(1),
            Some(2),
            Some(100),
            Some(101),
            Some(-1),
        ];
        let mut checked = 0;
        for expect in [Expect::Pass, Expect::Fail] {
            for exit in exits {
                for run in 0..=3u64 {
                    for failed in 0..=run {
                        let agrees = match exit {
                            None => false,
                            Some(0) => failed == 0,
                            Some(_) => failed >= 1 || run == 0,
                        };
                        let want = if !agrees {
                            (VerdictKind::InstrumentError, Some(Reason::ToolError))
                        } else if run == 0 {
                            (VerdictKind::InstrumentError, Some(Reason::ZeroSelected))
                        } else if (expect == Expect::Pass) == (failed == 0) {
                            (VerdictKind::Met, None)
                        } else {
                            (VerdictKind::Violated, None)
                        };
                        let v = decide(expect, &declared_outcome(run, failed), &raw(exit, false));
                        let case = format!("{expect:?} exit={exit:?} run={run} failed={failed}");
                        assert_eq!(kind_reason(&v), want, "{case}");
                        assert_eq!(v.evidence, Evidence::Strong, "{case}");
                        let tests = v.counts.tests.expect("counts on the record");
                        assert_eq!((tests.run, tests.failed), (run, failed), "{case}");
                        assert!(v.violations.is_empty(), "{case}");
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 2 * 7 * 10);
    }

    /// The agreement rule follows the source of the counts. The same counts
    /// and exit read differently for nextest (exits 0, 4, 100 only) and a
    /// declared suite (0, or any code with a failure or with nothing run).
    #[test]
    fn exit_agreement_follows_the_counts_source() {
        let nextest = |run, failed| {
            let mut outcome = declared_outcome(run, failed);
            if let ParseOutcome::Tests { source, .. } = &mut outcome {
                *source = TestEvidenceSource::SummaryLine;
            }
            outcome
        };
        // A script's plain `exit 1` on a failure agrees; nextest never exits 1.
        let v = decide(Expect::Fail, &declared_outcome(1, 1), &raw(Some(1), false));
        assert_eq!(kind_reason(&v), (VerdictKind::Met, None));
        let v = decide(Expect::Fail, &nextest(1, 1), &raw(Some(1), false));
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::ToolError))
        );
        // Nothing run: nextest says so only with exit 4; a script may use
        // any code, as runners do on an empty selection.
        for exit in [4, 1, 5] {
            let v = decide(
                Expect::Pass,
                &declared_outcome(0, 0),
                &raw(Some(exit), false),
            );
            assert_eq!(
                kind_reason(&v),
                (VerdictKind::InstrumentError, Some(Reason::ZeroSelected)),
                "exit {exit}"
            );
        }
        let v = decide(Expect::Pass, &nextest(0, 0), &raw(Some(4), false));
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::ZeroSelected))
        );
        let v = decide(Expect::Pass, &nextest(0, 0), &raw(Some(1), false));
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::ToolError))
        );
        // Tests run, none failed, and a non-zero exit: a disagreement for
        // both, nextest's exit 4 included.
        for outcome in [nextest(2, 0), declared_outcome(2, 0)] {
            let v = decide(Expect::Pass, &outcome, &raw(Some(4), false));
            assert_eq!(
                kind_reason(&v),
                (VerdictKind::InstrumentError, Some(Reason::ToolError))
            );
        }
        // A run killed by a signal has no exit to agree with, even when
        // nothing ran.
        let v = decide(Expect::Pass, &declared_outcome(0, 0), &raw(None, false));
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::ToolError))
        );
        // Exit 100 with failures agrees under both rules.
        for outcome in [nextest(2, 1), declared_outcome(2, 1)] {
            let v = decide(Expect::Pass, &outcome, &raw(Some(100), false));
            assert_eq!(kind_reason(&v), (VerdictKind::Violated, None));
        }
    }

    /// Honesty test 6 (unit half): generic-parser verdicts carry weak
    /// evidence, all three ways.
    #[test]
    fn weak_outcomes_carry_weak_evidence() {
        let v = decide(Expect::Pass, &ParseOutcome::Weak, &raw(Some(0), false));
        assert_eq!((v.kind, v.evidence), (VerdictKind::Met, Evidence::Weak));
        let v = decide(Expect::Pass, &ParseOutcome::Weak, &raw(Some(1), false));
        assert_eq!(
            (v.kind, v.evidence),
            (VerdictKind::Violated, Evidence::Weak)
        );
        let v = decide(Expect::Pass, &ParseOutcome::Weak, &raw(None, false));
        assert_eq!(
            (kind_reason(&v), v.evidence),
            (
                (VerdictKind::InstrumentError, Some(Reason::ToolError)),
                Evidence::Weak
            )
        );
    }

    #[test]
    fn broken_outcome_carries_its_reason() {
        let v = decide(
            Expect::AllCaught,
            &ParseOutcome::Broken(Reason::BaselineFailed),
            &raw(Some(4), false),
        );
        assert_eq!(
            kind_reason(&v),
            (VerdictKind::InstrumentError, Some(Reason::BaselineFailed))
        );
    }

    /// Combinations the config loader refuses can only be reached through a
    /// bug; they must resolve to an instrument error, never a guess.
    #[test]
    fn load_refused_combinations_are_instrument_errors_defensively() {
        let v = decide(Expect::Fail, &ParseOutcome::Weak, &raw(Some(1), false));
        assert_eq!(v.kind, VerdictKind::InstrumentError);
        let v = decide(
            Expect::Pass,
            &mutants_outcome(3, 0, 0, 0),
            &raw(Some(0), false),
        );
        assert_eq!(v.kind, VerdictKind::InstrumentError);
        let v = decide(
            Expect::AllCaught,
            &tests_outcome(3, 0, &[]),
            &raw(Some(0), false),
        );
        assert_eq!(v.kind, VerdictKind::InstrumentError);
    }
}
