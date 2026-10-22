// SPDX-License-Identifier: MIT OR Apache-2.0
//! The compact stdout contract and the canonical JSON serialization.
//!
//! `render_json` is the single source of truth for the verdict object:
//! `run --json`, `show --json`, and (M3) the MCP facade all emit exactly
//! this serialization — byte-identical for the same run.

use std::fmt::Write as _;

use crate::store::{RunRecord, RunState, RunTarget};
use crate::verdict::{Counts, Evidence, Reason, TIMED_OUT_PREFIX, Verdict, VerdictKind};

/// Printed violation lines are bounded; the full list stays in the store.
pub const MAX_VIOLATION_LINES: usize = 20;

/// The store-relative run dir, forward-slashed on every platform (the
/// pointer line is agent-facing and must be stable across OSes).
pub fn run_dir_rel(run_id: &str) -> String {
    format!(".panoptest/runs/{run_id}")
}

/// The canonical JSON run view: the record plus derived state and run dir.
/// Interrupted runs receive an explicit synthetic instrument-error verdict;
/// running runs remain verdict-less.
pub fn render_json(record: &RunRecord, state: RunState) -> String {
    let mut value = serde_json::to_value(record).expect("RunRecord serialization cannot fail");
    let object = value
        .as_object_mut()
        .expect("RunRecord serializes to an object");
    object.insert(
        "state".to_string(),
        serde_json::Value::String(
            match state {
                RunState::Finished => "finished",
                RunState::Running => "running",
                RunState::Interrupted => "interrupted",
            }
            .to_string(),
        ),
    );
    object.insert(
        "run_dir".to_string(),
        serde_json::Value::String(run_dir_rel(&record.run_id)),
    );
    if state == RunState::Interrupted {
        object.insert(
            "verdict".to_string(),
            serde_json::json!({
                "kind": "instrument_error",
                "reason": Reason::Interrupted.as_str(),
                "evidence": "strong",
                "counts": {}
            }),
        );
        if let Some(members) = object
            .get_mut("target")
            .and_then(|target| target.get_mut("members"))
            .and_then(serde_json::Value::as_array_mut)
        {
            for member in members {
                if member.get("state").and_then(|state| state.as_str()) == Some("running") {
                    member["state"] = serde_json::Value::String("interrupted".to_string());
                }
            }
        }
    }
    serde_json::to_string_pretty(&value).expect("JSON serialization cannot fail")
}

pub fn format_duration(secs: f64) -> String {
    if secs >= 60.0 {
        format!("{}m{:02}s", (secs / 60.0) as u64, (secs % 60.0) as u64)
    } else {
        format!("{secs:.1}s")
    }
}

pub fn verdict_label(verdict: &Verdict) -> String {
    match verdict.kind {
        VerdictKind::Met => "MET".to_string(),
        VerdictKind::Violated => "VIOLATED".to_string(),
        VerdictKind::InstrumentError => match verdict.reason {
            Some(reason) => format!("INSTRUMENT ERROR ({})", reason.as_str()),
            None => "INSTRUMENT ERROR".to_string(),
        },
    }
}

fn counts_line(counts: &Counts) -> String {
    if let Some(t) = &counts.tests {
        let not_run = t
            .not_run
            .map(|n| format!(", {n} not run (cancelled)"))
            .unwrap_or_default();
        format!(
            "tests: {} run, {} passed, {} failed, {} skipped{not_run}",
            t.run, t.passed, t.failed, t.skipped
        )
    } else if let Some(m) = &counts.mutants {
        format!(
            "mutants: {} generated, {} caught, {} missed, {} unviable, {} timeout",
            m.generated, m.caught, m.missed, m.unviable, m.timeout
        )
    } else {
        "no structural counts".to_string()
    }
}

/// The frozen compact contract: one verdict line, one counts line, a bounded
/// violation list, then the run id and the full-output pointer. A green run
/// is ~4 lines.
pub fn render_compact(record: &RunRecord) -> String {
    let mut out = String::new();
    let Some(verdict) = &record.verdict else {
        // `show` guards this; render defensively rather than panic.
        let _ = writeln!(out, "run {}: no verdict recorded", record.run_id);
        return out;
    };
    let duration = record
        .duration_secs
        .map(format_duration)
        .unwrap_or_else(|| "?s".to_string());
    let tool_exit = match record.tool_exit {
        Some(code) => format!("tool exit {code}"),
        None => "no tool exit".to_string(),
    };
    let qualifier = match verdict.evidence {
        Evidence::Strong => format!("strong evidence, {duration}, {tool_exit}"),
        Evidence::Weak => format!(
            "WEAK evidence: exit code only — no proof anything ran; {duration}, {tool_exit}"
        ),
    };
    let label = verdict_label(verdict);
    let trailer = match (verdict.kind, verdict.reason) {
        // Complete counts, but timed-out mutants have no verdict: the
        // reading is incomplete rather than empty.
        (VerdictKind::InstrumentError, Some(Reason::MutantTimeout)) => {
            " — incomplete: timed-out mutants have no verdict"
        }
        (VerdictKind::InstrumentError, Some(Reason::ToolMissing)) => {
            " — the suite's cargo subcommand is not installed (cargo's error is in stderr.log)"
        }
        (VerdictKind::InstrumentError, _) => " — the run measured nothing",
        _ => "",
    };
    let _ = writeln!(
        out,
        "{} {}: {label} ({qualifier}){trailer}",
        record.target_kind(),
        record.target_name()
    );
    let _ = writeln!(out, "{}", counts_line(&verdict.counts));
    if let RunTarget::Gate { members, .. } = &record.target {
        for member in members {
            let status = match &member.verdict {
                Some(verdict) => verdict_label(verdict),
                None => format!("{:?}", member.state).to_lowercase(),
            };
            let _ = writeln!(
                out,
                "member {}: {}{}",
                member.suite,
                status,
                member
                    .run_id
                    .as_deref()
                    .map(|id| format!(" (run {id})"))
                    .unwrap_or_default()
            );
        }
    }
    let prefix = if verdict.counts.mutants.is_some() {
        "missed"
    } else {
        "failed"
    };
    for line in verdict.violations.iter().take(MAX_VIOLATION_LINES) {
        // A `mutant_timeout` record's timed-out entries carry their own
        // label; everything else gets the record's.
        if prefix == "missed" && line.starts_with(TIMED_OUT_PREFIX) {
            let _ = writeln!(out, "{line}");
        } else {
            let _ = writeln!(out, "{prefix}: {line}");
        }
    }
    if verdict.violations_total as usize > MAX_VIOLATION_LINES {
        let _ = writeln!(
            out,
            "+{} more: panoptest show {} --json",
            verdict.violations_total as usize - MAX_VIOLATION_LINES,
            record.run_id
        );
    }
    let _ = writeln!(out, "run {}", record.run_id);
    let _ = writeln!(out, "full output: {}/", run_dir_rel(&record.run_id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::{MutantCounts, Reason, TestCounts};

    fn record(verdict: Verdict) -> RunRecord {
        RunRecord {
            schema: 1,
            run_id: "20260816-120000Z-1-000001".to_string(),
            parent_run_id: None,
            target: RunTarget::Suite {
                name: "demo".to_string(),
                argv: vec!["cargo".to_string(), "test".to_string()],
                cwd: ".".to_string(),
                env_names: Vec::new(),
            },
            // Fixtures predate provenance deliberately: `None` is the
            // shape a pre-0.3 record deserializes to, and these assert the
            // rest of the view still renders without it.
            context: None,
            started: "2026-08-16T12:00:00Z".to_string(),
            finished: Some("2026-08-16T12:00:12Z".to_string()),
            duration_secs: Some(12.3),
            tool_exit: Some(0),
            verdict: Some(verdict),
        }
    }

    fn verdict(kind: VerdictKind, violations: Vec<String>) -> Verdict {
        Verdict {
            kind,
            reason: None,
            evidence: Evidence::Strong,
            counts: Counts {
                tests: Some(TestCounts {
                    run: 128,
                    passed: 128,
                    failed: 0,
                    skipped: 5,
                    not_run: None,
                }),
                mutants: None,
            },
            violations_total: violations.len() as u64,
            violations,
        }
    }

    #[test]
    fn green_run_is_four_lines() {
        let text = render_compact(&record(verdict(VerdictKind::Met, Vec::new())));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert_eq!(
            lines[0],
            "suite demo: MET (strong evidence, 12.3s, tool exit 0)"
        );
        assert_eq!(lines[1], "tests: 128 run, 128 passed, 0 failed, 5 skipped");
        assert_eq!(lines[2], "run 20260816-120000Z-1-000001");
        assert_eq!(
            lines[3],
            "full output: .panoptest/runs/20260816-120000Z-1-000001/"
        );
    }

    #[test]
    fn violations_are_bounded_with_a_pointer() {
        let many: Vec<String> = (0..25).map(|i| format!("src/lib.rs:{i}: m")).collect();
        let mut v = verdict(VerdictKind::Violated, many);
        v.counts = Counts {
            tests: None,
            mutants: Some(MutantCounts {
                generated: 30,
                caught: 5,
                missed: 25,
                unviable: 0,
                timeout: 0,
            }),
        };
        let text = render_compact(&record(v));
        assert_eq!(
            text.lines().filter(|l| l.starts_with("missed: ")).count(),
            MAX_VIOLATION_LINES
        );
        assert!(
            text.contains("+5 more: panoptest show 20260816-120000Z-1-000001 --json"),
            "{text}"
        );

        // Exactly at the bound every violation is shown: no pointer line.
        let exact: Vec<String> = (0..MAX_VIOLATION_LINES)
            .map(|i| format!("src/lib.rs:{i}: m"))
            .collect();
        let mut v = verdict(VerdictKind::Violated, exact);
        v.counts = Counts {
            tests: None,
            mutants: Some(MutantCounts {
                generated: 25,
                caught: 5,
                missed: MAX_VIOLATION_LINES as u64,
                unviable: 0,
                timeout: 0,
            }),
        };
        let text = render_compact(&record(v));
        assert_eq!(
            text.lines().filter(|l| l.starts_with("missed: ")).count(),
            MAX_VIOLATION_LINES,
            "{text}"
        );
        assert!(!text.contains(" more: panoptest show"), "{text}");
    }

    /// An interrupted gate marks only the member that was running when it
    /// stopped; finished and pending members keep their states.
    #[test]
    fn interrupted_gate_marks_only_the_running_member() {
        use crate::store::{GateMemberRecord, GateMemberState};

        let member = |suite: &str, state: GateMemberState| GateMemberRecord {
            suite: suite.to_string(),
            run_id: None,
            state,
            duration_secs: None,
            tool_exit: None,
            verdict: None,
        };
        let mut rec = record(verdict(VerdictKind::Met, Vec::new()));
        rec.finished = None;
        rec.verdict = None;
        rec.target = RunTarget::Gate {
            name: "verify".to_string(),
            members: vec![
                member("a", GateMemberState::Finished),
                member("b", GateMemberState::Running),
                member("c", GateMemberState::Pending),
            ],
        };
        let json: serde_json::Value =
            serde_json::from_str(&render_json(&rec, RunState::Interrupted)).unwrap();
        let states: Vec<&str> = json["target"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, ["finished", "interrupted", "pending"]);
    }

    /// A cancelled run's counts say so on the counts line, so a partial
    /// count is never read as a census of the suite.
    #[test]
    fn a_cancelled_run_names_what_never_ran() {
        let mut v = verdict(VerdictKind::Violated, vec!["a::b".to_string()]);
        v.counts.tests = Some(TestCounts {
            run: 1,
            passed: 0,
            failed: 1,
            skipped: 0,
            not_run: Some(3),
        });
        let text = render_compact(&record(v));
        assert!(
            text.contains("tests: 1 run, 0 passed, 1 failed, 0 skipped, 3 not run (cancelled)"),
            "{text}"
        );
    }

    /// A `mutant_timeout` record lists what it measured, each line labelled
    /// for what it is, and does not claim to have measured nothing.
    #[test]
    fn mutant_timeout_lists_missed_and_timed_out_mutants() {
        let mut v = verdict(
            VerdictKind::InstrumentError,
            vec![
                "src/lib.rs:1: m".to_string(),
                "timeout: src/lib.rs:2: t".to_string(),
            ],
        );
        v.reason = Some(Reason::MutantTimeout);
        v.counts = Counts {
            tests: None,
            mutants: Some(MutantCounts {
                generated: 5,
                caught: 3,
                missed: 1,
                unviable: 0,
                timeout: 1,
            }),
        };
        let text = render_compact(&record(v));
        assert!(text.contains("\nmissed: src/lib.rs:1: m\n"), "{text}");
        assert!(text.contains("\ntimeout: src/lib.rs:2: t\n"), "{text}");
        assert!(!text.contains("missed: timeout:"), "{text}");
        assert!(!text.contains("measured nothing"), "{text}");
    }

    #[test]
    fn weak_evidence_is_always_marked() {
        let mut v = verdict(VerdictKind::Met, Vec::new());
        v.evidence = Evidence::Weak;
        v.counts = Counts::default();
        let text = render_compact(&record(v));
        assert!(text.contains("WEAK evidence: exit code only"), "{text}");
    }

    #[test]
    fn instrument_error_names_the_reason_and_the_non_measurement() {
        let mut v = verdict(VerdictKind::InstrumentError, Vec::new());
        v.reason = Some(Reason::ZeroSelected);
        let text = render_compact(&record(v));
        assert!(text.contains("INSTRUMENT ERROR (zero_selected)"), "{text}");
        assert!(text.contains("— the run measured nothing"), "{text}");
    }

    /// A stranger without cargo-nextest is told what is missing, not that
    /// their build failed.
    #[test]
    fn tool_missing_says_the_subcommand_is_not_installed() {
        let mut v = verdict(VerdictKind::InstrumentError, Vec::new());
        v.reason = Some(Reason::ToolMissing);
        let text = render_compact(&record(v));
        assert!(text.contains("INSTRUMENT ERROR (tool_missing)"), "{text}");
        assert!(text.contains("cargo subcommand is not installed"), "{text}");
    }

    #[test]
    fn json_carries_the_forward_slashed_run_dir() {
        let text = render_json(
            &record(verdict(VerdictKind::Met, Vec::new())),
            RunState::Finished,
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["run_dir"],
            ".panoptest/runs/20260816-120000Z-1-000001".to_string()
        );
        assert_eq!(value["verdict"]["kind"], "met");
    }

    #[test]
    fn json_represents_running_and_interrupted_states_explicitly() {
        let mut record = record(verdict(VerdictKind::Met, Vec::new()));
        record.finished = None;
        record.verdict = None;
        let running: serde_json::Value =
            serde_json::from_str(&render_json(&record, RunState::Running)).unwrap();
        assert_eq!(running["state"], "running");
        assert!(running.get("verdict").is_none());

        let interrupted: serde_json::Value =
            serde_json::from_str(&render_json(&record, RunState::Interrupted)).unwrap();
        assert_eq!(interrupted["state"], "interrupted");
        assert_eq!(interrupted["verdict"]["kind"], "instrument_error");
        assert_eq!(interrupted["verdict"]["reason"], "interrupted");
    }
}
