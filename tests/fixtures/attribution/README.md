# Attribution fixtures: cargo-mutants per-mutant logs

Real captures, copied byte for byte (never edit them; recapture instead).
They feed `scripts/mutants-attribution-table.py`, the table for
`scripts/mutants-attribution.py`.

- **Tools:** cargo-mutants 27.1.0, cargo-nextest 0.9.137
- **OS:** macOS (Darwin 27.2.0), arm64
- **Date:** 2026-11-03
- **Command:** from this repository, on the tree committed as `5a726a1`:
  `CARGO_MUTANTS_JOBS=8 cargo run --locked -- run self-mutants-diff --param diff=target/mutants.diff`.
  That runs `cargo mutants --in-diff target/mutants.diff --test-tool=nextest`
  with 8 jobs.
- **Exit code:** 0 (`self-mutants-diff: MET`, 313 generated, 290 caught)
- **Run directory:** `.panoptest/runs/20261103-224837Z-3817-000000/`
  (local only)

| Fixture | Source log under `artifacts/mutants.out/` | Mutant | What it shows |
|---|---|---|---|
| `timeout-kill.log` | `log/src__metrics.rs_line_980_col_43.log` | `src/metrics.rs:980:43: replace + with - in decode_members` | Caught only by a nextest TIMEOUT. A `TERMINATING` line comes before the final `Summary`; only the failure list after it counts. |
| `timing-test-kill.log` | `log/src__metrics.rs_line_400_col_20_001.log` | `src/metrics.rs:400:20: replace match guard … with false in run_bounded` | Caught by a FAIL of a test whose name marks it timing-sensitive (`…_hangs_…`). |
| `aimed-kill.log` | `log/src__metrics.rs_line_108_col_5.log` | `src/metrics.rs:108:5: replace switched_on -> Result<bool, String> with Ok(true)` | Caught by an ordinary FAIL of an aimed test. |

The logs carry this machine's absolute paths, as the other captures here do.

## A cargo-test log

`cargo-test-kill.log` is the same kind of log from a sweep run with
cargo's own test runner instead of nextest.

- **Tools:** cargo-mutants 27.1.0, cargo and rustc 1.95.0
- **OS:** macOS (Darwin 27.2.0), arm64
- **Date:** 2026-12-13
- **Command:** from this repository, on the tree committed as `ada88c3`:
  `cargo mutants --test-tool=cargo --file src/metrics.rs --re '^src/metrics\.rs:81:5: replace switched_on -> Result<bool, String> with Ok\(true\)$' --output <a scratch directory> -- --lib`.
  The `-- --lib` keeps cargo's test run to the library's own tests.
- **Exit code:** 0 (`1 mutant tested in 18s: 1 caught`)

| Fixture | Source log under `mutants.out/` | Mutant | What it shows |
|---|---|---|---|
| `cargo-test-kill.log` | `log/src__metrics.rs_line_81_col_5.log` | `src/metrics.rs:81:5: replace switched_on -> Result<bool, String> with Ok(true)` | Caught by a FAIL in libtest's own format (`test … ... FAILED`), with no nextest `Summary`. |

**Synthetic parts:**
- The table builds each `outcomes.json` itself, so it can point at these
  logs in any combination. Its field names (`outcomes`, `summary`,
  `log_path`, `scenario.Mutant.name`) match the 27.1.0 capture in
  `tests/fixtures/mutants/missed/outcomes.json`.
- For the re-run tests it also lays the logs out as a run directory
  (`<run>/artifacts/mutants.out`) and writes the run's `meta.json`. Its
  fields (`schema`, `target.argv`, `target.cwd`, `target.env_names`,
  `context.config_root`) match a real schema-1 run's `meta.json`.
- For a log with no `Summary`, the table cuts `timing-test-kill.log` off
  where its `Summary` begins, as a killed sweep's log would end, and joins
  `cargo-test-kill.log` to it.
