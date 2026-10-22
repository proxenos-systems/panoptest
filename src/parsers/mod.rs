// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parsers turn a finished run's stored output into structural evidence.
//! Each parser is honest about what it can prove: the generic parser yields
//! only weak evidence (an exit code proves no selection), and anything
//! unreadable is `Broken` — never a guess.

pub mod mutants;
pub mod nextest;

use std::collections::BTreeMap;
use std::io::Read;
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
        Prepared::Mutants(prep) => mutants::parse(prep, run_dir, tool_exit),
    }
}

/// cargo's exit for a subcommand it cannot find — the same code nextest
/// uses for a failed build (capture-pinned, `tests/fixtures/cargo/`).
const CARGO_NO_SUCH_COMMAND_EXIT: i32 = 101;

/// Whether cargo refused the run because `cargo-<subcommand>` is not
/// installed: exit 101 with ``error: no such command: `<subcommand>` ``
/// on stderr. cargo prints it first, so only the head of the log is read.
pub(crate) fn cargo_subcommand_missing(
    run_dir: &Path,
    tool_exit: Option<i32>,
    subcommand: &str,
) -> bool {
    if tool_exit != Some(CARGO_NO_SUCH_COMMAND_EXIT) {
        return false;
    }
    let Ok(file) = std::fs::File::open(run_dir.join("stderr.log")) else {
        return false;
    };
    let mut head = Vec::new();
    if file.take(4096).read_to_end(&mut head).is_err() {
        return false;
    }
    let wanted = format!("error: no such command: `{subcommand}`");
    String::from_utf8_lossy(&head)
        .lines()
        .any(|line| line.trim_end() == wanted)
}
