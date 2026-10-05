# nextest fixtures — capture provenance

Captured 2026-08-16 on macOS (Darwin 25.6.0) with **cargo-nextest 0.9.137**
against `tests/fixtures/both-colours-crate/`, by running the commands below
in that crate (junit captures used a temporary `.config/nextest.toml` with
`[profile.default.junit] path = "junit.xml"`; it is not committed — the
fixture crate deliberately exercises the summary-line path in e2e tests).

Real captures (stderr of `cargo nextest run --color never` with
`CARGO_TERM_COLOR=never`, junit from `target/nextest/default/junit.xml`):

- `summary-pass.txt` / `junit-pass.xml` — plain run, 2 tests. Note the
  frozen fact this pins: **the failed clause is omitted when zero** and the
  Summary line is indented, on **stderr**.
- `summary-fail.txt` / `junit-fail.xml` — `PANOPTEST_FIXTURE_BASELINE_RED=1`
  (tool exit 100). Pins the `FAIL [...] (N/M) name` line shape.
- `summary-zero.txt` / `junit-zero.xml` — `-E 'test(=no_such_test)'` (tool
  exit **4**, nextest's documented NO_TESTS_RUN). Pins that a Summary line
  ("0 tests run") and a junit report (`tests="0"`) ARE still produced.
- `summary-single.txt` — `-E 'test(=kills_all_mutants)'`; pins the singular
  "1 test run" and that filtered-out tests count as skipped.
- `summary-pass-ansi.txt` — the same passing run with ANSI color forced by
  the calling environment; pins that the parser strips escapes rather than
  trusting consumers to set CARGO_TERM_COLOR.

- `summary-cancelled.txt` — captured 2026-10-04 (cargo-nextest 0.9.137)
  from a scratch crate of 5 tests whose first fails, run as
  `cargo +stable nextest run -j 1` (tool exit 100). Fail-fast cancels the
  rest: the Summary reads `1/5 tests run:` and a `warning: 4/5 tests were
  not run` line follows.
- `summary-cancelled-skipped.txt` — the same crate with one test filtered
  out by `-E` (`1/4 tests run: ..., 1 skipped`); pins that N counts
  selected tests only. The capture's `Compiling` line, which named the
  scratch path, is removed.

Synthetic (marked so; shaped on the real captures + nextest docs, not
reproduced locally):

- `summary-flaky.txt` — the `(1 flaky)` parenthetical after passed.
- `summary-leaky.txt` — the `(1 leaky)` parenthetical after passed.
- `summary-crlf.txt` — the passing line with CRLF endings (Windows
  captures); pins the `\r?$` tolerance. `.gitattributes` keeps every file
  here byte-exact on checkout.
