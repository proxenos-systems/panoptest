# cargo-mutants fixtures — capture provenance

Captured 2026-08-16 on macOS (Darwin 25.6.0) with **cargo-mutants 27.1.0**
(the documented tested version; CI pins the same) run against
`tests/fixtures/both-colours-crate/`. Each directory holds the relevant
files from a real run's `mutants.out/` (per-mutant `logs/`, `debug.log`,
`diff/`, `lock.json`, and `mutants.json` stripped for size — the parser
reads only the four `*.txt` files; `outcomes.json` kept where produced, for
provenance).

| dir | command | tool exit |
|---|---|---|
| `all-caught/` | `cargo mutants` | 0 — 7 generated, 7 caught |
| `missed/` | `PANOPTEST_FIXTURE_WEAKEN=1 cargo mutants` | 2 — 7 missed (env inheritance into scratch trees verified live) |
| `zero-mutants/` | `cargo mutants -f 'src/nope.rs'` | **0** — zero generated is NOT a distinct exit; note `outcomes.json` is not even written |
| `baseline-red/` | `PANOPTEST_FIXTURE_BASELINE_RED=1 cargo mutants` | 4 — baseline failed |

`killed/` is a later capture: 2026-12-13, macOS 27.2.1 (Darwin 27.2.0),
cargo-mutants 27.1.0, the same crate in a scratch git repository. The
sweep was run through panoptest (`panoptest run mutants-killed`, suite
`cmd = ["cargo-mutants", "mutants"]`, `timeout = "3s"`), which killed the
tool's process group at its suite timeout; there is no tool exit. The
tool was run directly, with `CARGO` unset, so it ran `cargo` from `PATH`
and `outcomes.json` names it as plain `cargo`: run as `cargo mutants`,
it records cargo's full toolchain path, which carries the capturing
user's home directory (the captures above do). It keeps the four `*.txt`
files and `outcomes.json` exactly as the kill left them (5 of the crate's
7 mutants have an outcome). It pins that a killed sweep's `outcomes.json`
still reads, so the metrics ledger records the run's cost
(`metrics::read_outcomes`).

Also capture-verified: `CARGO_MUTANTS_OUTPUT=<dir>` relocates the artifacts
(the tool creates `mutants.out/` INSIDE the named dir) — the mechanism
panoptest uses to land every sweep's evidence in the run store.

Synthetic (marked so; shaped on the real captures' line format, not
reproduced locally — no fixture-crate mutant hangs its tests):

- `timeout/` — tool exit 3: 2 caught, 1 missed, 1 timed out. Pins that a
  `mutant_timeout` reading keeps the missed mutant and names the timed-out
  one.
