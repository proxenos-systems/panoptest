# Under nextest's default fail-fast profile, test counts are partial, and on the summary-line path the run is unparseable

> Status: **fixed** in v0.5.0 (options 1 and 2). Found 2026-10-02 in a
> field run (an agent driving panoptest over MCP in a Linux VM guest).

## What happens

nextest's default profile stops scheduling tests after the first
failure. On the junit path (any `cmd` that starts `cargo nextest run`),
cancelled tests are simply absent from the report. panoptest counts the
testcase nodes, so the record says `violated` with, for example,
`run: 111` and gives no sign that more tests existed. The verdict is
honest, since a failure was observed. The counts are not a census, and
nothing in the record says so.

On the summary-line fallback, used for a wrapper panoptest does not
recognise, such as `cargo +stable nextest run …`, it is worse. A
cancelled run's summary reads `1/4 tests run: …`. panoptest's summary
regex expects `N tests run:`, so a well-formed summary of a real test
failure is recorded as `instrument_error` / `unparseable_output`.

## Evidence

- panoptest's own `self-tests` suite in the field run's VM guest (0.4.2
  at `0654238`): `violated` with 110 passed and 1 failed, so 111 counted.
  The suite has 138 tests, and `cargo nextest run --no-fail-fast` ran
  146 across both suites, 144 passed. Every suite written later in the
  field run passed `--no-fail-fast` to get full counts.
- Reproduced on `b882f7b` (cargo-nextest 0.9.137) with a scratch crate
  of 4 tests, the first failing, run with `-j 1`:
  - `cmd = ["cargo", "nextest", "run", "-j", "1"]` gives `violated`,
    `tests: {run: 1, passed: 0, failed: 1, skipped: 0}`, `tool_exit`
    100. Three tests are unaccounted for.
  - `cmd = ["cargo", "+stable", "nextest", "run", "-j", "1"]` gives
    `instrument_error` / `unparseable_output`, `counts: {}`, `tool_exit`
    100. The stored `stderr.log` held
    `Summary [   0.005s] 1/4 tests run: 0 passed, 1 failed, 0 skipped`
    and `warning: 3/4 tests were not run due to test failure`.
- `summary_re` (`src/parsers/nextest.rs:239-247`) anchors on
  `\]\s+(\d+) tests? run:`, which cannot match `1/4 tests run:`.
  Recognition of `cargo nextest run` is a literal match on the first
  three argv elements (`src/parsers/nextest.rs:137-139`). `parse_junit`
  (`:202-237`) counts only the testcase nodes present.

## Why it matters

A count is read as a measurement of the suite. "111 run, 1 failed"
invites "the other 110 pass", which the run never showed. On the
fallback path, a plain test failure is reported as panoptest failing to
read its tool, the opposite attribution
([unparseable-output-hides-build-and-listing-failures.md][unparse]).

## Options

Options 1 and 2 were chosen (2026-10-04); the README also carries the one line option 3 asked for.

1. **Parse the cancelled form.** Accept `M/N tests run:` in the summary
   regex, and record N, or `N − M` as a `not_run` count, beside the
   counts. Only the fallback path has N for free.
2. **Say it in the record.** When nextest reports cancellation (the
   `not run due to test failure` warning, or a summary with `M/N`), set
   a flag or a `cancelled` count, so a partial count can't be mistaken
   for a census.
3. **Document it.** One README line: under fail-fast, counts cover the
   tests that ran. Pass `--no-fail-fast` (or configure the profile) when
   a census is wanted.

## Non-goals

- Changing the verdict, or injecting `--no-fail-fast`. Fail-fast is the
  consumer's choice, and `violated` is correct either way.

[unparse]: unparseable-output-hides-build-and-listing-failures.md
