# Changelog

All notable changes to panoptest are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[SemVer](https://semver.org/).

## [Unreleased]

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
