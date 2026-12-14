// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parsers turn a finished run's stored output into structural evidence.
//! Each parser is honest about what it can prove: the generic parser yields
//! only weak evidence (an exit code proves no selection), and anything
//! unreadable is `Broken` — never a guess.

pub mod declared;
pub mod mutants;
pub mod nextest;

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

use crate::config::ParserKind;
use crate::verdict::{MutantCounts, Reason, TestCounts};

/// Where a test-run's counts came from.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TestEvidenceSource {
    Junit,
    SummaryLine,
    /// The suite's own command wrote them to the counts file panoptest
    /// named (the declared parser).
    Declared,
}

/// What a parser could prove about a finished run.
#[derive(Clone, Debug)]
pub enum ParseOutcome {
    /// A test run with structural counts (nextest or declared parser). `failed` holds
    /// failed-test names when the source provides them.
    Tests {
        counts: TestCounts,
        failed: Vec<String>,
        source: TestEvidenceSource,
    },
    /// A mutation run with structural counts (mutants parser). `caught`,
    /// `missed`, `unviable` and `timed_out` hold one human-readable line per
    /// caught, surviving, unbuildable and timed-out mutant, verbatim from the
    /// tool's `*.txt` files. `caught` and `unviable` feed only the metrics
    /// ledger: it needs `caught` to see a gap close, and all four to count
    /// each file's results.
    Mutants {
        counts: MutantCounts,
        caught: Vec<String>,
        missed: Vec<String>,
        unviable: Vec<String>,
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
/// isolated per-run JUnit configuration; a declared suite is told where to
/// write its counts.
pub enum Prepared {
    Generic,
    Declared(declared::Prep),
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
        ParserKind::Declared => Ok(Prepared::Declared(declared::prepare(run_dir, env)?)),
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
        Prepared::Declared(prep) => declared::parse(prep),
        Prepared::Nextest(prep) => nextest::parse(prep, run_dir, tool_exit),
        Prepared::Mutants(prep) => mutants::parse(prep, run_dir, tool_exit),
    }
}

/// cargo's exit for a subcommand it cannot find — the same code nextest
/// uses for a failed build (capture-pinned, `tests/fixtures/cargo/`).
const CARGO_NO_SUCH_COMMAND_EXIT: i32 = 101;

/// How much of a stored stream the parsers read. cargo's refusal comes
/// first, but a rustup proxy installing a pinned toolchain prints its
/// progress before cargo starts.
const STREAM_BYTES: u64 = 64 * 1024;

/// Whether cargo refused the run because a subcommand it was asked for —
/// the parser's own tool or a wrapper such as `cargo llvm-cov nextest` —
/// is not installed: exit 101 with ``error: no such command: `<name>` ``
/// on stderr, colour codes and all (`CARGO_TERM_COLOR=always`).
pub(crate) fn cargo_subcommand_missing(run_dir: &Path, tool_exit: Option<i32>) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    if tool_exit != Some(CARGO_NO_SUCH_COMMAND_EXIT) {
        return false;
    }
    let Some(head) = read_head(&run_dir.join("stderr.log"), STREAM_BYTES) else {
        return false;
    };
    let re = RE.get_or_init(|| {
        Regex::new(r"(?m)^error: no such command: `[^`]+`\r?$")
            .expect("no-such-command regex compiles")
    });
    re.is_match(&strip_ansi(&head))
}

pub(crate) fn strip_ansi(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("ansi regex compiles"));
    re.replace_all(text, "").into_owned()
}

/// The first `max` bytes of a stored stream.
fn read_head(path: &Path, max: u64) -> Option<String> {
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(max)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The last `max` bytes of a stored stream.
pub(crate) fn read_tail(path: &Path, max: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(max))).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// A captured cargo stream from `tests/fixtures/cargo/`, written as a run
/// dir's `stderr.log`.
#[cfg(test)]
pub(crate) fn write_cargo_capture(run_dir: &Path, name: &str) {
    let capture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cargo")
        .join(name);
    let bytes = std::fs::read(&capture).unwrap_or_else(|e| panic!("{}: {e}", capture.display()));
    std::fs::write(run_dir.join("stderr.log"), bytes).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch::Scratch;

    /// Both windows at, under and over the file's length: the tail keeps
    /// the last `max` bytes, the head the first.
    #[test]
    fn stream_windows_keep_their_end_of_the_file() {
        let scratch = Scratch::outside_repo("parsers-stream-windows");
        let path = scratch.path().join("stderr.log");
        std::fs::write(&path, "0123456789").unwrap();
        assert_eq!(read_tail(&path, 4).as_deref(), Some("6789"));
        assert_eq!(read_tail(&path, 10).as_deref(), Some("0123456789"));
        assert_eq!(read_tail(&path, 64).as_deref(), Some("0123456789"));
        assert_eq!(read_head(&path, 4).as_deref(), Some("0123"));
        assert_eq!(read_head(&path, 64).as_deref(), Some("0123456789"));
        assert_eq!(read_tail(&scratch.path().join("absent"), 4), None);
    }
}
