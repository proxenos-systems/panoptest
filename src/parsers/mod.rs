// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parsers turn a finished run's stored output into structural evidence.
//! Each parser is honest about what it can prove: the generic parser yields
//! only weak evidence (an exit code proves no selection), and anything
//! unreadable is `Broken` — never a guess.

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::ParserKind;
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

/// Per-parser state captured BEFORE the child is spawned (the mutants
/// parser injects its artifact redirection into the env; the nextest parser
/// snapshots the junit file for the staleness guard).
pub enum Prepared {
    Generic,
}

/// Pre-spawn hook. The generic parser needs nothing; the nextest and
/// mutants parsers land later in M2 and extend this dispatch.
pub fn prepare(
    kind: ParserKind,
    _run_dir: &Path,
    _cwd: &Path,
    _argv: &[String],
    _env: &mut BTreeMap<String, String>,
) -> Result<Prepared, String> {
    match kind {
        ParserKind::Generic => Ok(Prepared::Generic),
        ParserKind::Nextest => Err("the nextest parser is not implemented yet".to_string()),
        ParserKind::Mutants => Err("the mutants parser is not implemented yet".to_string()),
    }
}

/// Post-run parse of the stored output. The generic parser can prove
/// nothing beyond the exit code, and says so.
pub fn parse(prepared: &Prepared, _run_dir: &Path, _tool_exit: Option<i32>) -> ParseOutcome {
    match prepared {
        Prepared::Generic => ParseOutcome::Weak,
    }
}
