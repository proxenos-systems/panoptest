# Working on panoptest

Instructions for coding agents (and the humans reviewing them). panoptest
sells evidence that tests mean something, so its own tests are held to the
same standard: a change is done when the gates below are green, not when
the code compiles.

## Toolchain

- Rust 1.88 or newer (`rust-version` in `Cargo.toml`).
- **cargo-nextest 0.9.137** and **cargo-mutants 27.1.0** — the versions CI
  pins (`.github/workflows/ci.yml`). Install them; the e2e tests panic
  without them. `PANOPTEST_ALLOW_MISSING_TOOLS=1` skips them *loudly* on a
  machine that cannot have them; never set it in CI or to make a run pass.

## Before every push

```console
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo nextest run --locked
cargo test --doc --locked
cargo run --locked -- check verify          # self-tests + self-e2e, through panoptest
```

…plus mutation testing of the lines you changed under `src/` (next
section). CI runs the same on Linux, macOS and Windows with
`CARGO_TERM_COLOR=always`; if a change reads tool output, run its tests
with that set too.

## Mutation testing

Every change to `src/` is mutation-tested before it is pushed, and a
surviving mutant blocks the change. Tests that pass on broken code are the
failure panoptest exists to catch.

- **On every push, sweep the lines your branch changed:**

  ```console
  git diff origin/main... -- 'src/*.rs' > target/mutants.diff
  cargo run --locked -- run self-mutants-diff --param diff=target/mutants.diff
  ```

  It must read `met`. This costs minutes, where a whole-file sweep of
  `store.rs` or `mcp.rs` costs over ten, so the rule stays cheap enough to
  keep: the full sweep before each release sets a clean baseline, and
  diff-scoped sweeps on every change keep it. CI runs a focused gate on
  `src/verdict.rs` (`check integrity`) and, once it lands, the same
  diff-scoped gate on each PR. A diff that touches no Rust source reads `instrument_error`
  (`unparseable_output`) with "Diff changes no Rust source files" in
  `stderr.log`; there is nothing to sweep, so skip the step.
- **Moving code counts as changing it.** Moved lines are in the diff, so
  they are mutated again in their new place, and any gap they carried comes
  with them.
- **Sweep a whole file** (`run self-mutants --param file=src/<file>.rs`)
  when a diff-scoped sweep cannot see the risk, as in the last two cases
  below.
- **A `missed` mutant** needs a test that fails on it. Assert the value the
  mutant changes, at the boundary it changes (see
  `stream_windows_keep_their_end_of_the_file` in `src/parsers/mod.rs`).
- **A timed-out mutant is not caught.** It usually hangs a loop or a wait;
  look for a test that fails fast instead of waiting out the timeout.
- **A mutant that cannot change observable behaviour** (an equivalent
  mutant): prefer rewriting the code so the mutant does not exist —
  `read_tail` seeks to `len.saturating_sub(max)` instead of branching on
  `len > max`. If that is not reasonable, propose an `exclude_re` entry in
  `.cargo/mutants.toml` with a one-line reason, and leave the decision to a
  maintainer. Never add an exclusion on your own authority to turn a gate
  green.
- **Weakening or deleting a test** needs a sweep of the code it covered,
  even if that code is unchanged: a diff-scoped gate cannot see a test
  that stopped asserting.
- **Full sweep of `src/`** before every release, and in the same PR as any
  bump of the cargo-mutants pin (new versions add mutation operators, so
  old code grows new mutants):

  ```console
  for f in $(git ls-files 'src/*.rs'); do   # git's * crosses directories
    cargo run -q --locked -- run self-mutants --param "file=$f" || echo "GAP: $f"
  done
  ```

  `self-mutants` carries an `artifact_budget`: a mutant that loops in code
  that prints can otherwise fill a disk.

## Contract surfaces

The exit codes, the registry format (`schema = 1`), the verdict and
`reason` strings, and the MCP tool shapes are frozen until 1.0 (README,
"Stability"). Changes to them are additive only, named in `CHANGELOG.md`
under `[Unreleased]`, and pinned by a test (e.g.
`kinds_serialize_to_the_contract_strings` in `src/verdict.rs`). Every
user-visible change gets a CHANGELOG line.

## Fixtures

Parser fixtures under `tests/fixtures/` are byte-exact (`.gitattributes`
marks them `-text`) and are **real captures** of the tool's output. Each
directory's README records the tool version, OS, date, exact command and
exit code. A synthetic fixture is allowed only when the case cannot be
reproduced, and its README says so. Do not hand-edit a capture; recapture
it. A tool-version bump re-captures the fixtures it affects.

## Test names

The `e2e_` prefix is load-bearing: the `self-tests` and `self-e2e` suites
in `panoptest.toml` split on it by nextest filterset, and panoptest's
`zero_selected` guard catches a rename that empties either one.
