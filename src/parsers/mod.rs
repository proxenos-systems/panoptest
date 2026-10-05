// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parsers turn a finished run's stored output into structural evidence.
//! Each parser is honest about what it can prove: the generic parser yields
//! only weak evidence (an exit code proves no selection), and anything
//! unreadable is `Broken` — never a guess.

pub mod mutants;
pub mod nextest;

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
    /// and `timed_out` hold one human-readable line per surviving and per
    /// timed-out mutant, verbatim from the tool's `*.txt` files.
    Mutants {
        counts: MutantCounts,
        missed: Vec<String>,
        timed_out: Vec<String>,
    },
    /// Exit code only — no proof anything was selected (generic parser).
    Weak,
    /// The output could not be understood, or the tool reported a condition
    /// that makes counts meaningless (baseline red, bad diff, ...).
    Broken(Reason),
}

/// Per-parser state captured before the child is spawned. Mutants redirects
/// its artifact directory; recognized nextest invocations receive an
/// isolated per-run JUnit configuration.
pub enum Prepared {
    Generic,
    Nextest(nextest::Prep),
    Mutants(mutants::Prep),
}

/// Pre-spawn hook for parser-owned artifact isolation.
pub fn prepare(
    kind: ParserKind,
    run_dir: &Path,
    cwd: &Path,
    argv: &mut Vec<String>,
    env: &mut BTreeMap<String, String>,
) -> Result<Prepared, String> {
    match kind {
        ParserKind::Generic => Ok(Prepared::Generic),
        ParserKind::Nextest => Ok(Prepared::Nextest(nextest::prepare(
            run_dir, cwd, argv, env,
        )?)),
        ParserKind::Mutants => Ok(Prepared::Mutants(mutants::prepare(run_dir, env))),
    }
}

/// Post-run parse of the stored output. The generic parser can prove
/// nothing beyond the exit code, and says so.
pub fn parse(prepared: &Prepared, run_dir: &Path, tool_exit: Option<i32>) -> ParseOutcome {
    match prepared {
        Prepared::Generic => ParseOutcome::Weak,
        Prepared::Nextest(prep) => nextest::parse(prep, run_dir, tool_exit),
        Prepared::Mutants(prep) => mutants::parse(prep, tool_exit),
    }
}
