# cargo fixtures — capture provenance

Captured 2026-10-22 on macOS (Darwin 27.0.0) with **cargo 1.95.0**, in a
scratch copy of `tests/fixtures/both-colours-crate/`, with an empty
`CARGO_HOME` and a `PATH` holding only the toolchain's `bin/` plus
`/usr/bin:/bin`, so cargo could find neither cargo-nextest nor cargo-mutants
(cargo searches `$CARGO_HOME/bin` as well as `PATH`).

Real captures (stderr; stdout was empty):

| file | command | tool exit |
|---|---|---|
| `no-such-command-nextest.txt` | `cargo nextest run` | 101 |
| `no-such-command-mutants.txt` | `cargo mutants run` | 101 |
| `no-such-command-nextest-ansi.txt` | `CARGO_TERM_COLOR=always cargo nextest run` | 101 |

Pins that a missing cargo subcommand exits **101** — the same code
nextest uses for a failed build — and that the first stderr line is
``error: no such command: `<sub>` `` in both cases. The `-ansi` capture
pins that forced colour (GitHub Actions sets `CARGO_TERM_COLOR=always`)
wraps `error` and its colon in escape codes, so the line must be matched
after stripping them.
