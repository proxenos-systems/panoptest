# A finished mutation run with one timed-out mutant reads as an instrument error, and its missed list is dropped

> Status: **fixed** in v0.5.0 (option 2). Found 2026-10-04 in a field
> run (an agent driving panoptest over MCP in a Linux VM guest).

## What happens

cargo-mutants exits 3 whenever at least one mutant hits its test timeout,
even when every other mutant was tested and the run finished. panoptest
maps exit 3 with `timeout > 0` to `instrument_error` / `mutant_timeout`,
the [v0.2 amendment][amend] that made a timed-out mutant "incomplete
evidence, not an all-caught success". The counts on the record are
complete. But the instrument-error path stores no violations, so
`get_violations` returns zero items and the names of the missed mutants
are only available from stdout.

## Evidence

- In the field run, 10 `expect = "all-caught"` mutation runs on
  third-party crates covered 5,396 mutants. 9 of them had at least one
  timed-out mutant (between 1 and 21 each), and all 9 read
  `instrument_error` / `mutant_timeout` with `tool_exit = 3`. Every one of
  the 9 also had `missed > 0` (between 20 and 952). The one run with no
  timeouts read `violated` with its 13 misses listed. That was panoptest
  0.4.2 at `174f877`, the same tree as `b882f7b`.
- Every client agent whose run hit this flagged it and special-cased
  `reason == "mutant_timeout"` as a valid measurement. Two reported that
  `get_violations` returned 0 items for 20 and 65 missed mutants, and
  scraped the `MISSED` lines from stdout instead. That ran into the
  `get_output` cap ([mcp-reads-stop-short-of-the-evidence.md][reads]).
- `src/verdict.rs:233`:
  `Some(3) if counts.timeout > 0 => broken(Reason::MutantTimeout, evidence, c)`.
  `broken()` (`src/verdict.rs:154-162`) always passes `Vec::new()` as the
  violations, so the `missed` list the parser returned is discarded.
- `src/parsers/mutants.rs:58-73` reads `timeout.txt` line by line but
  keeps only its length (`:71`). So the names of the timed-out mutants are
  not in the record either. They exist only in
  `artifacts/mutants.out/timeout.txt`.

## Why it matters

An `all-caught` contract is already falsified by a single missed mutant,
whatever the timed-out mutants would have shown. When `missed > 0`, the
timeout is not what keeps the run from a verdict. Today's reading
nevertheless sends the caller to "the instrument failed", hides the
violations behind stdout, and makes a gate stop with
`member_instrument_error` rather than as a violation. A rule that every
client works around is a rule the clients no longer read.

## Options

Option 2 was chosen (2026-10-04). Options 1 and 2 change frozen contract
text ([kickoff-v0.md][amend]), so either would need a recorded
amendment.

1. **Violated when `missed > 0`, whatever the timeouts.** Exit 3 with
   missed mutants reads `violated` with the missed list. The
   `mutant_timeout` instrument error stays for the case it was written
   for: `missed == 0` with timeouts, where no all-caught claim can be
   made.
2. **Keep the reading and keep the evidence.** Exit 3 stays
   `instrument_error` / `mutant_timeout`, but the record carries the
   missed list (and the names from `timeout.txt`), so `get_violations`
   pages them. This needs `broken()` to accept violations, or a separate
   field.
3. **Document it only.** State in the README and the tool descriptions
   that `mutant_timeout` arrives with complete counts, and where the
   names are on disk.

[amend]: ../kickoff-v0.md
[reads]: mcp-reads-stop-short-of-the-evidence.md
