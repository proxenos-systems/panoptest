// SPDX-License-Identifier: MIT OR Apache-2.0
//! The verdict data model: what a run resolves to, with structural evidence.
//! The decision engine (`decide`) lands with the expectation semantics; this
//! module owns the shapes that persist in `meta.json` and serialize to
//! `--json` (and, in M3, the MCP facade — one source of truth).

use serde::{Deserialize, Serialize};

use crate::exit;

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
    /// The tool could not be started at all.
    SpawnFailed,
    /// The tool ran but its output could not be understood.
    UnparseableOutput,
    /// The tool crashed, was killed externally, or contradicted itself.
    ToolError,
    /// The run ended without a verdict being recorded (read-time state).
    Interrupted,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::ZeroSelected => "zero_selected",
            Reason::ZeroMutants => "zero_mutants",
            Reason::BaselineFailed => "baseline_failed",
            Reason::BadDiff => "bad_diff",
            Reason::Timeout => "timeout",
            Reason::SpawnFailed => "spawn_failed",
            Reason::UnparseableOutput => "unparseable_output",
            Reason::ToolError => "tool_error",
            Reason::Interrupted => "interrupted",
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
    /// The bounded violation list: missed-mutant lines or failed test names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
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
    }

    #[test]
    fn verdict_kind_maps_to_frozen_exit_codes() {
        let v = |kind| Verdict {
            kind,
            reason: None,
            evidence: Evidence::Strong,
            counts: Counts::default(),
            violations: Vec::new(),
        };
        assert_eq!(v(VerdictKind::Met).exit_code(), 0);
        assert_eq!(v(VerdictKind::Violated).exit_code(), 2);
        assert_eq!(v(VerdictKind::InstrumentError).exit_code(), 4);
    }
}
