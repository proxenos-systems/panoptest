# panoptest

> πανόπτης, "all-seeing" — evidence-grade test orchestration for agent-driven
> development.
>
> *Quis custodiet ipsos custodes?* Your tests watch your code; panoptest
> watches the tests.

**Status: v0.2.0, pre-alpha.** The core engine and MCP facade are
self-hosting. Named gates make mutation testing part of the same required
verification contract as ordinary tests. The original design record lives
in [docs/kickoff-v0.md](docs/kickoff-v0.md); its v0.2 amendments supersede
the early frozen sketches.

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
- **Named verification gates** — `[gate.name] suites = [...]` composes suites
  in order. `panoptest check <gate>` runs them sequentially and stops on the
  first violation or instrument error. Mutation suites are ordinary gate
  members, not a separate best-effort workflow.
- **Expectation contracts with three-valued verdicts** — every run resolves to
  `Met`, `Violated`, or `InstrumentError`, with structural evidence attached
  (tests selected/run/failed; mutants generated/caught/missed). "Zero tests
  selected", "zero mutants generated", and "baseline already failing" are
  instrument errors — never a pass. `expect = "fail"` is a first-class
  contract for splice/discriminate workflows: the run must select ≥ 1 test
  **and** observe ≥ 1 failure.
- **Bounded output** — a green run prints a handful of lines; full logs and
  artifacts land in a pruned local run store (`.panoptest/runs/`) for
  explicit, streaming retrieval (`panoptest output <run> --grep … --tail …`).
  Complete violations live in an immutable JSONL sidecar; status reads carry
  only a five-item/2 KiB preview.
- **MCP-native** — `panoptest mcp` serves the same core over the Model
  Context Protocol: suite and gate discovery/start, state-aware
  `run_status`, hard-capped `get_output`, paginated `get_violations`, and
  `cancel_run`. Long runs never block a turn.
- **Parsers** — cargo-nextest, cargo-mutants, and a generic exit-code parser
  (which honestly marks its verdicts as weak evidence). Recognized nextest
  commands receive a per-run JUnit/store configuration, so concurrent runs
  cannot consume each other's reports. Cargo-mutants exit 3 is an
  instrument error (`mutant_timeout`), never an all-caught success.

## Registry and gates

```toml
schema = 1

[suite.tests]
cmd = ["cargo", "nextest", "run", "--locked"]
parser = "nextest"

[suite.mutants]
cmd = ["cargo", "mutants", "--file", "{file}", "--test-tool=nextest"]
params = ["file"]
parser = "mutants"
expect = "all-caught"

[gate.integrity]
suites = ["tests", "mutants"]
```

Run the whole contract with:

```console
panoptest check integrity --param file=src/verdict.rs
```

## Exit codes (frozen)

| Code | Meaning |
|---|---|
| 0 | expectation met |
| 1 | usage error |
| 2 | expectation violated |
| 4 | instrument error — no trustworthy verdict was produced |

## MCP setup (Claude Code)

Install the binary somewhere on `PATH` (until a packaged release exists):

```
cargo install --path .
```

Then drop a `.mcp.json` at the consuming repo's root (beside its
`panoptest.toml`):

```json
{
  "mcpServers": {
    "panoptest": { "command": "panoptest", "args": ["mcp"] }
  }
}
```

Smoke test: start `claude` in that repo, approve the `panoptest` server
when prompted, and check `/mcp` shows the eight tools. Then, from the
session: `list_suites`/`list_gates` inspect the registry;
`start_run`/`start_gate` return a run id immediately; `run_status` polls
the complete state-aware record; `get_output` retrieves a bounded excerpt,
and `get_violations` pages the full violation list. MCP output/violation
retrieval honors its documented 8192-byte hard caps. The server
resolves the registry from its working directory, so the `.mcp.json` must
live in the repo whose suites it serves.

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
