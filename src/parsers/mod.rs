// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parsers turn a finished run's stored output into structural evidence.
//! Each parser is honest about what it can prove: the generic parser yields
//! only weak evidence (an exit code proves no selection), and anything
//! unreadable is `Broken` — never a guess.

use crate::verdict::{MutantCounts, Reason, TestCounts};

/// Where a test-run's counts came from.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TestEvidenceSource {
    Junit,
    SummaryLine,
}

/// What a parser could prove about a finished run.
#[derive(Clone, Debug)]
pub enum ParseOutcome {
    /// A test run with structural counts (nextest parser). `failed` holds
    /// failed-test names when the source provides them.
    Tests {
        counts: TestCounts,
        failed: Vec<String>,
        source: TestEvidenceSource,
    },
    /// A mutation run with structural counts (mutants parser). `missed`
    /// holds one human-readable line per surviving mutant.
    Mutants {
        counts: MutantCounts,
        missed: Vec<String>,
    },
    /// Exit code only — no proof anything was selected (generic parser).
    Weak,
    /// The output could not be understood, or the tool reported a condition
    /// that makes counts meaningless (baseline red, bad diff, ...).
    Broken(Reason),
}
