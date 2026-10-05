# `unparseable_output` covers a compile failure, a test-listing failure, and a real parse failure alike

> Status: **fixed** in v0.5.0 (option 1). Found 2026-10-02 in a field
> run (an agent driving panoptest over MCP in a Linux VM guest).

## What happens

The nextest parser ignores nextest's exit code. When a run produces no
fresh junit report and no `Summary` line, the reason is always
`unparseable_output`, with empty counts. That happens when the crate
does not compile, and when a test binary fails while nextest lists its
tests. Neither is a parse failure: nextest reported each one clearly,
with its own exit code. The verdict, `instrument_error`, is right. The
reason points the reader at panoptest's parser rather than at the build.

## Evidence

- In the field run, three of 23 third-party crates read
  `unparseable_output` for three different reasons. Two did not compile
  in the suite's configuration: lemmy-help's tests need
  `--all-features`, and bitcode needs a nightly toolchain. The third,
  toon-rust, panicked while nextest listed its tests, because a shallow
  clone left a git submodule (`spec/`) empty. Every client agent found
  the cause in `stderr.log`, not in the record (panoptest 0.4.2 at
  `0654238`).
- Reproduced on `b882f7b` (cargo-nextest 0.9.137) with scratch crates.
  A suite whose `cmd` asks for a feature that does not exist (nextest
  exit 101, build failed) and a test binary that panics when listed
  (nextest exit 104) both record
  `instrument_error` / `unparseable_output` with `counts: {}`. The
  record's top-level `tool_exit` holds 101 or 104. The reason does not
  use it.
- `nextest::parse` (`src/parsers/nextest.rs:185-197`) takes no exit code.
  `parse_summary_streams` (`:299-308`) falls through to
  `ParseOutcome::Broken(Reason::UnparseableOutput)`. The mutants parser,
  by contrast, decides exits 1, 4, 5, 6, and 70 before reading any
  artifact (`src/parsers/mutants.rs:37-45`).
- A fail-fast-cancelled run whose command is not exactly
  `cargo nextest run` also lands here, although its summary is
  well-formed ([nextest-counts-are-fail-fast-partials.md][ff]).

## Why it matters

"Your build is broken" and "panoptest could not read the tool" call for
opposite next steps: fix the environment or the suite, or report a
panoptest bug. The record already holds the fact that tells them apart
(`tool_exit`), but the one field a client branches on hides it. Every
client in the field run paid for that with a manual dig through
`stderr.log`.

## Options

Option 1 was chosen (2026-10-04), with the reasons named `build_failed`
and `list_failed`. New reason strings are additive to a frozen set, so
each option is an amendment.

1. **Reasons keyed on nextest's exit code.** Before parsing, map 101 to
   a `build_failed` reason and 104 to a `list_failed` reason (names to
   be chosen), mirroring how the mutants parser treats exit 4. Keep
   `unparseable_output` for genuine parse failures.
2. **Keep the reason, add a pointer.** Leave `unparseable_output`, but
   attach a bounded excerpt: the last `error:` lines of `stderr.log`, or
   the exit code's meaning in words.
3. **Fold into `tool_error`.** Treat a non-test exit of nextest as the
   existing `tool_error` ("the tool crashed … or contradicted itself").
   This needs no new reason, but it is less specific.

[ff]: nextest-counts-are-fail-fast-partials.md
