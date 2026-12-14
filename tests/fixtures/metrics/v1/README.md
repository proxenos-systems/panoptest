# Metrics files, format version 1

A real capture: this repository's own metrics day file
(`.git/panoptest/metrics/2026-11-03.jsonl.gz`), copied byte for byte while
the day was still live. It is one gzip member per run, from builds of
branch `feat/metrics-ledger` up to `2c4c2e4`.

- **Tool:** panoptest on that branch, plus cargo-nextest 0.9.137 and
  cargo-mutants 27.1.0 for the runs it records.
- **OS:** macOS (Darwin 27.2.0), arm64
- **Date:** 2026-11-03
- **Capture:** a byte-for-byte copy of the live day file. It is not one
  command's output: it holds every run recorded that day. The command
  that copied it was not recorded.
- **Commands and exit codes:** each run was one of these three commands,
  run from this repository with `[metrics] enabled = true`. Their exit
  codes were not recorded either; the table derives them from the verdicts
  the entries record (0 met, 2 violated, 4 instrument error). This falls
  short of the fixture rule in AGENTS.md (the exact command and exit code),
  and is accepted by the maintainer as a stated deviation: a live day
  cannot be captured again.

  | Command | Runs | Exit codes |
  |---|---|---|
  | `cargo run -- check verify` | 6 (each records `self-tests` and `self-e2e`) | 0 every time |
  | `cargo run -- run self-mutants-diff --param diff=target/mutants.diff` | 6 | 0 four times; 2 once; 4 once (`mutant_timeout`) |
  | `cargo run -- run self-attribution-table` | 1 | 0 |
- **Contents:** 19 entries, all `"v": 1`; 6 are mutation sweeps. Some of
  them predate the `missed_at` and `caught_at` fields, so they show how
  older version-1 lines read.

**Why it is pinned:** history of this format was collected before the
first release, in a consumer's working wave. `version_1_metrics_files_stay_readable`
(tests/core.rs) requires every later build to read all of it with nothing
skipped. A new entry version must keep reading version 1, or migrate it.
