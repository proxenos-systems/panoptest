# Changelog

All notable changes to panoptest are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[SemVer](https://semver.org/).

## [0.2.1] — 2026-08-17

- Fixed: a `parser = "nextest"` suite could not run at all in a repository
  whose `.config/nextest.toml` defines test groups. v0.2.0 installed its own
  generated config in nextest's `--config-file` slot and handed the
  repository's config back through `--tool-config-file`, but nextest requires
  test groups defined by a tool to be namespaced `@tool:<name>:…` while a
  repository config may only use bare names — so nextest refused the config
  (exit 96) and the suite surfaced as `InstrumentError(unparseable_output)`.
  The slots are now the right way round: panoptest's isolated store, derived
  profile, and JUnit path ride the tool slot, and the consumer's config is
  left for nextest to resolve at its own top priority. This also removes a
  silent-drop hazard — the old path guessed the user config at
  `<suite cwd>/.config/nextest.toml` while nextest resolves it from the cargo
  workspace root, so a suite with `cwd = "subdir"` lost it with no error at
  all. Regression-pinned end to end by a consumer fixture declaring a
  plain-named test group, a shape panoptest's own config cannot produce.

## [0.2.0] — 2026-08-16

- Named fail-fast verification gates: `[gate.<name>] suites = [...]`,
  `panoptest check <gate>`, derived parameter unions, linked parent/child run
  records, group-aware listing/retention, and compact per-member reports.
  The self-hosting `integrity` gate makes a focused mutation sweep of
  `src/verdict.rs` a first-class Linux CI check.
- Hardened structural evidence: nextest counts must match its exact
  0/4/100 exit vocabulary; recognized `cargo nextest run` commands receive
  a per-run isolated config, store, profile, and JUnit report; cargo-mutants
  exit 3 now resolves to `InstrumentError(mutant_timeout)`.
- Hardened the run store with collision-checked sortable ids, strict run-id
  confinement, atomic `meta.json` replacement, and immutable
  `violations.jsonl` sidecars. Status metadata carries at most five
  violation items/2 KiB; explicit CLI views hydrate the complete list.
  Config and run-record `schema = 1` are intentionally redefined in place;
  pre-0.2 stored runs are not migrated.
- Output retrieval now reads logs incrementally instead of loading whole
  files. JSON views are state-aware for running, finished, and interrupted
  runs; interrupted records receive an explicit synthetic instrument-error
  verdict.
- MCP expands to eight tools with `list_gates`, `start_gate`, and bounded
  `get_violations` pagination (10 items/4 KiB by default; hard caps of
  50 items/8 KiB). `run_status` uses the complete state-aware record shape
  in every state.
- New dependency: `atomic-write-file` for durable replacement of run
  metadata.

## [0.1.0] — 2026-08-16

- M3 — the MCP facade: `panoptest mcp` serves stdio MCP with the five
  frozen tools (`list_suites`, `start_run`, `run_status`, `get_output`,
  `cancel_run`). `start_run` spawns the panoptest CLI itself
  (`run … --json --print-run-id`, a new additive flag releasing the run id
  on stderr once the started record exists), so both surfaces share one
  execution path; verdict JSON is single-sourced from the canonical
  serialization and byte-identical to `show --json` (honesty test 10).
  `run_status` is exact for supervised runs (a tombstoning child table —
  a cancelled or dead run reads `interrupted` immediately) and
  store-truthful for foreign ones; `get_output` clamps to the frozen caps
  (default 4096 bytes, hard cap 8192). The runner now owns process-group
  kill semantics: the tool runs as its own group leader, wall-clock-cap
  and cancel kills take the whole group (best-effort `taskkill /T` on
  Windows), the tool's pid lands in `<run_dir>/tool.pid`, and SIGINT/
  SIGTERM are forwarded so Ctrl-C still ends the whole run without
  fabricating a verdict.
- New dependencies: `rmcp` (pinned exact), `tokio` (mcp module only),
  `schemars`, and `libc` (Unix). **MSRV raised 1.85 → 1.88** — the rmcp
  3.1.2 floor; deliberate, per the convention that MSRV moves only with a
  changelog entry.
- M2 — the core engine, self-hosting: `panoptest.toml` registry (schema 1,
  strict validation, argv-only `{param}` templating), the runner
  (file-backed stdio, wall-clock caps), the pruned run store
  (`.panoptest/runs/`, env-override names only), the three-valued
  expectation engine with count/exit disagreement honesty, three parsers
  (cargo-mutants; cargo-nextest junit-first with a staleness snapshot +
  summary fallback; generic, honestly weak), the full CLI
  (init/list/run/runs/show/output with `--json` as the single canonical
  serialization), honesty tests 1–9 with real captured fixtures and a
  both-colours e2e battery, and CI that installs pinned tools and runs the
  built binary on the repo's own suites. Exit constants renamed to the
  documentation-exact `EXPECTATION_MET` / `USAGE_ERROR` /
  `EXPECTATION_VIOLATED` / `INSTRUMENT_ERROR` (values unchanged).
- Repo bootstrap: reserved CLI surface, frozen exit-code contract
  (0 met / 1 usage / 2 violated / 4 instrument error), CI on
  Linux/macOS/Windows, dual MIT OR Apache-2.0 licensing, and the frozen v0
  design document (`docs/kickoff-v0.md`).
