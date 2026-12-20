# Working on panoptest

Instructions for coding agents (and the humans reviewing them). panoptest
sells evidence that tests mean something, so its own tests are held to the
same standard: a change is done when the gates below are green, not when
the code compiles.

## Toolchain

- Rust 1.88 or newer (`rust-version` in `Cargo.toml`).
- **python3**, for the mutation-attribution check and its table
  (`scripts/mutants-attribution.py`, `self-attribution-table`). It must
  resolve by that name: on Windows the python.org installer provides
  `python` and `py` but not `python3`. CI's Windows leg adds a
  `python3.exe` beside `python.exe` when it is missing.
- **cargo-nextest 0.9.137** and **cargo-mutants 27.1.0** — the versions CI
  pins (`.github/workflows/ci.yml`). Install them; the e2e tests panic
  without them. `PANOPTEST_ALLOW_MISSING_TOOLS=1` skips them *loudly* on a
  machine that cannot have them; never set it in CI or to make a run pass.
- **cargo-deny 0.21.0**, the version CI's pinned `cargo-deny-action`
  bundles, for a dependency change (below).

## Before every push

```console
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo nextest run --locked
cargo test --doc --locked
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
cargo run --locked -- check verify          # self-tests, self-e2e and the attribution table
cargo package --locked --list | diff -u .github/package-list.txt -   # the files the .crate ships
```

…plus mutation testing of the lines you changed under `src/` (next
section). A change to `Cargo.toml` or `Cargo.lock` also runs
`cargo deny check licenses bans sources` (`deny.toml`); a change to
`.github/workflows/claude-review.yml`,
`.github/workflows/claude-review-session.yml` or `scripts/review-probe.py`
also runs `python3 -I scripts/review-probe.py` (needs `gh` and `jq`).
The probe pins both workflow files by sha256 (`PINNED`): an edit to
either updates its pin in the same change.

CI (`.github/workflows/ci.yml`) runs every command in the block above on
Linux, macOS and Windows with `CARGO_TERM_COLOR=always`, then
`cargo run --locked -- runs`; if a change reads tool output, run its tests
with that set too. On Windows it first makes sure `python3` resolves (see
Toolchain). On Linux it also runs:

- `cargo check --locked --all-targets` on the `rust-version` toolchain;
- the cargo-deny check above;
- `check integrity` on `src/verdict.rs`;
- the review probe's static checks on every PR (no secret needed), and,
  on a PR that changes the review's posture, its layer 3: one Claude
  session under the review's policy, which needs the review's token (a
  `review-probe` environment secret: each run waits for an admin's
  approval). Such a PR from a fork or from Dependabot gets no token, so
  it is carry-only: a maintainer carries the change in a branch of this
  repository.

`ci-gate` passes only when every other job succeeded, so it is the job to
require. It is the required check only once a branch ruleset requires
it. RustSec advisories run nightly (`advisories.yml`) and never block a
PR.

The `cargo package` line is CI's `package` check, which runs on Linux.
Commit first: cargo refuses to list while a file it would package is
uncommitted. When a change adds, removes or renames a file under `src/`,
or changes `include` in `Cargo.toml`, commit it, then regenerate the
snapshot with `cargo package --locked --list > .github/package-list.txt`
and commit that too. The snapshot is of a clean git checkout, so it lists
the `.cargo_vcs_info.json` that cargo adds only there.

## Reporting results

- **Quote the evidence.** Name each command you ran and its final line
  (nextest's `Summary`, panoptest's `suite …: MET`). A filtered run,
  a `--lib` run or a single test passing is not "green".
- **A bug fix carries its proof.** Its regression test is shown failing on
  the code before the fix (revert the fix, run the test, restore it), and
  the report says so. A test that would have passed anyway proves nothing.
- **Before pushing, an agent gets one fresh review of the branch diff**
  from a reviewer that did not write it. Only an explicit "clean" passes.
  A finding that changes behaviour, a contract surface or security goes to
  the maintainer, not into a quick fix. Stop after two review rounds and
  report what is left.
- **At most two pushes to fix a red CI run.** After that, stop and report
  the failing job's URL and what you tried.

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
  diff-scoped gate on each PR. A diff with no mutable code reads
  `instrument_error` (`unparseable_output`), with one of three messages in
  the run's logs: "Diff file is empty" (the branch changes no `src/*.rs`
  file), "Diff changes no Rust source files", or "No mutants to filter" (a
  comment- or test-only edit, or a renamed file; see the next rule). Only
  those three mean there is nothing to sweep; any other `instrument_error`
  is a failure.
- **Parallel sweeps are allowed, with an attribution check.**
  `CARGO_MUTANTS_JOBS=<n>` runs n mutants at once (unset, it runs one).
  Size n to the machine: each job builds its own copy of the tree, so
  memory and disk usually run out before cores do. Start near half the
  cores and back off if the machine swaps or a sweep slows down. For
  example, 8 jobs on an 18-core laptop took a 313-mutant sweep from about
  30 minutes to about 5. A loaded machine can fail a test for reasons
  unrelated to the mutant — a timing-sensitive assertion, or nextest's
  slow-timeout killing a test that merely ran slowly — which scores the
  mutant caught. So a parallel sweep's `met` counts only together with:

  ```console
  python3 -I scripts/mutants-attribution.py \
      .panoptest/runs/<run-id>/artifacts/mutants.out --aimed '<tests for your change>'
  ```

  It exits 0 when it flags nothing. It exits 2 on unreadable input, or
  when the sweep caught nothing to attribute: fine for a `met` sweep whose
  mutants were all unviable (no catch, so none that load could fake), and
  otherwise a sign of the wrong directory; stderr says which. For each
  mutant it flags, it prints a command that re-runs that one mutant: the
  run's own command from its `meta.json`, without `--jobs`, `--in-diff`,
  `--shard`, `--sharding`, `--iterate`, `--output` or any `--re`, plus a
  `--re` matching only that mutant (escaped and anchored: a bare name can
  match no mutant and still exit 0) and a fresh scratch `--output`, so the
  sweep's own output is never overwritten. Run it as printed, in a POSIX
  shell (Git Bash on Windows), with the suite's `env` set as the script's
  note says: it must report exactly one mutant tested, and caught. A
  flagged mutant that fails its re-run gets a test aimed at it. Quote the
  script's summary line, and each re-run's, next to the sweep's. A change
  to the script runs its table:
  `cargo run --locked -- run self-attribution-table`.
- **Moving code counts as changing it.** Moved lines are in the diff, so
  they are mutated again in their new place, and any gap they carried comes
  with them. A renamed file is the exception: its diff has no hunks, so
  the diff sweep reads "No mutants to filter". Sweep it whole at its new
  path.
- **Sweep a whole file** (`run self-mutants --param file=src/<file>.rs`)
  when a diff-scoped sweep cannot see the risk, as in the last two cases
  below.
- **A `missed` mutant** needs a test that fails on it. Assert the value the
  mutant changes, at the boundary it changes (see
  `stream_windows_keep_their_end_of_the_file` in `src/parsers/mod.rs`).
- **A survivor in code for another OS** (`cfg(windows)` swept on macOS,
  say) is recorded, not "fixed", until it is swept on that OS.
- **Never pass `--in-place`.** cargo-mutants then mutates your working
  tree, and an interrupted run leaves a mutant in it.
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

What panoptest itself defines is frozen until 1.0 (README, "Stability"):
the exit-code meanings, the registry format (`schema = 1`), the verdict and
`reason` strings, the MCP tool names, input schemas, structured results and
byte caps, and the refusal codes `root_mismatch` and `branch_mismatch`.
Changes to them are additive only, named in `CHANGELOG.md` under
`[Unreleased]`, and pinned by a test (e.g.
`kinds_serialize_to_the_contract_strings` in `src/verdict.rs`). The results
of `get_metrics` are experimental and not frozen.

The MCP protocol layer that the rmcp library supplies is not frozen: the
handshake and version negotiation, methods panoptest does not offer, the
limit on message size, the way an output schema is written, and the answers
and exit codes for input outside the protocol. Do not add code to keep it
as it was across a library bump; name the changes in `CHANGELOG.md`.

Every user-visible change gets a CHANGELOG line.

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
