# panoptest

> πανόπτης, "all-seeing" — evidence-grade test orchestration for agent-driven
> development.
>
> *Quis custodiet ipsos custodes?* Your tests watch your code; panoptest
> watches the tests.

**Status: pre-alpha.** The core engine (M2) is implemented and self-hosting:
registry, runner, run store, three parsers, the expectation engine, and the
full CLI below. The MCP facade (`panoptest mcp`) is M3 and still a stub. The
design is frozen in [docs/kickoff-v0.md](docs/kickoff-v0.md).

## Why

Coding agents run tests constantly, and today they consume the runner's raw
output. Two failure modes follow:

1. **Context flooding.** A mutation-testing sweep or a large suite prints
   hundreds of lines per run, repeated across a session — most of it evidence
   of nothing.
2. **Instrument lies.** A test selector that matches zero tests can be
   byte-for-byte indistinguishable from a failing test to anything that checks
   only exit codes (some runners exit non-zero on "0 tests run"). A harness
   can report "all mutations caught" while exercising nothing.

panoptest treats a test run as an **instrument reading**, not a text stream.

## What it does

- **Registered suites** — a `panoptest.toml` in your repo names each suite: an
  argv array (no shell, ever), a parser, and an expectation.
- **Expectation contracts with three-valued verdicts** — every run resolves to
  `Met`, `Violated`, or `InstrumentError`, with structural evidence attached
  (tests selected/run/failed; mutants generated/caught/missed). "Zero tests
  selected", "zero mutants generated", and "baseline already failing" are
  instrument errors — never a pass. `expect = "fail"` is a first-class
  contract for splice/discriminate workflows: the run must select ≥ 1 test
  **and** observe ≥ 1 failure.
- **Bounded output** — a green run prints a handful of lines; full logs and
  artifacts land in a pruned local run store (`.panoptest/runs/`) for
  explicit, bounded retrieval (`panoptest output <run> --grep … --tail …`).
- **MCP-native** (M3, upcoming) — `panoptest mcp` serves the same core over
  the Model Context Protocol: `list_suites`, `start_run` (async — long runs
  never block a turn), `run_status`, `get_output` (hard-capped per call),
  `cancel_run`.
- **Parsers** — cargo-nextest, cargo-mutants, and a generic exit-code parser
  (which honestly marks its verdicts as weak evidence).

## Exit codes (frozen)

| Code | Meaning |
|---|---|
| 0 | expectation met |
| 1 | usage error |
| 2 | expectation violated |
| 4 | instrument error — no trustworthy verdict was produced |

## Non-goals (v0)

Coverage, flake detection, watch mode, remote execution, being a test
framework, replacing your runner. LLM summarization of stored output is
planned post-v0 — OFF by default, via a user-configured OpenAI-compatible
endpoint, with deterministic pre-trimming.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Copyright © 2026 Proxenos Systems PBC.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
