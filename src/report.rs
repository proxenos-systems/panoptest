// SPDX-License-Identifier: MIT OR Apache-2.0
//! The compact stdout contract and the canonical JSON serialization.
//!
//! `render_json` is the single source of truth for the verdict object:
//! `run --json`, `show --json`, and (M3) the MCP facade all emit exactly
//! this serialization — byte-identical for the same run.

use std::fmt::Write as _;

use crate::store::RunRecord;
use crate::verdict::{Counts, Evidence, Verdict, VerdictKind};

/// Printed violation lines are bounded; the full list stays in the store.
pub const MAX_VIOLATION_LINES: usize = 20;

/// The store-relative run dir, forward-slashed on every platform (the
/// pointer line is agent-facing and must be stable across OSes).
pub fn run_dir_rel(run_id: &str) -> String {
    format!(".panoptest/runs/{run_id}")
}

/// The canonical JSON verdict object: the full record plus the derived
/// `run_dir`. Pretty-printed; do not introduce a second serialization.
pub fn render_json(record: &RunRecord) -> String {
    let mut value = serde_json::to_value(record).expect("RunRecord serialization cannot fail");
    value
        .as_object_mut()
        .expect("RunRecord serializes to an object")
        .insert(
            "run_dir".to_string(),
            serde_json::Value::String(run_dir_rel(&record.run_id)),
        );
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
        format!(
            "tests: {} run, {} passed, {} failed, {} skipped",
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
    let trailer = match verdict.kind {
        VerdictKind::InstrumentError => " — the run measured nothing",
        _ => "",
    };
    let _ = writeln!(
        out,
        "suite {}: {label} ({qualifier}){trailer}",
        record.suite
    );
    let _ = writeln!(out, "{}", counts_line(&verdict.counts));
    let prefix = if verdict.counts.mutants.is_some() {
        "missed"
    } else {
        "failed"
    };
    for line in verdict.violations.iter().take(MAX_VIOLATION_LINES) {
        let _ = writeln!(out, "{prefix}: {line}");
    }
    if verdict.violations.len() > MAX_VIOLATION_LINES {
        let _ = writeln!(
            out,
            "+{} more: panoptest show {} --json",
            verdict.violations.len() - MAX_VIOLATION_LINES,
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
            run_id: "20260816-120000Z-1".to_string(),
            suite: "demo".to_string(),
            argv: vec!["cargo".to_string(), "test".to_string()],
            cwd: ".".to_string(),
            env_names: Vec::new(),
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
                }),
                mutants: None,
            },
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
        assert_eq!(lines[2], "run 20260816-120000Z-1");
        assert_eq!(lines[3], "full output: .panoptest/runs/20260816-120000Z-1/");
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
            text.contains("+5 more: panoptest show 20260816-120000Z-1 --json"),
            "{text}"
        );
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

    #[test]
    fn json_carries_the_forward_slashed_run_dir() {
        let text = render_json(&record(verdict(VerdictKind::Met, Vec::new())));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["run_dir"],
            ".panoptest/runs/20260816-120000Z-1".to_string()
        );
        assert_eq!(value["verdict"]["kind"], "met");
    }
}
