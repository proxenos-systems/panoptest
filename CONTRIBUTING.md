# Contributing to panoptest

Thanks for considering a contribution. panoptest sells evidence that tests
mean something, so its own tests are held to the same standard: a change is
done when the checks below are green, not when it compiles.
[AGENTS.md](AGENTS.md) holds the full working rules; they apply to humans
too. This page is the short version.

## Toolchain

- **Rust 1.88 or newer.** `rust-version` in [Cargo.toml](Cargo.toml) is the
  minimum supported version; it moves only with a CHANGELOG entry.
- **cargo-nextest 0.9.137** and **cargo-mutants 27.1.0**, the versions CI
  pins in [.github/workflows/ci.yml](.github/workflows/ci.yml) and the
  versions the parser fixtures were captured with:

  ```console
  cargo install --locked cargo-nextest@0.9.137 cargo-mutants@27.1.0
  ```

- **python3**, for `check verify`'s attribution table
  (`self-attribution-table`) and the mutation-attribution check. It must
  resolve by that name: on Windows the python.org installer provides
  `python` and `py` but not `python3`. CI's Windows leg adds a
  `python3.exe` beside `python.exe` when it is missing.

The end-to-end tests run both tools for real and panic if either is
missing. On a machine that cannot have them, `PANOPTEST_ALLOW_MISSING_TOOLS=1`
skips those tests *loudly* (each prints `SKIPPED: …`). Never set it in CI,
and never set it to make a run pass: a skipped e2e test is not a green one.

## Running the tests

```console
cargo nextest run --locked      # unit, integration and e2e tests
cargo test --doc --locked       # nextest does not run doctests
```

## Before you open a pull request

```console
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo nextest run --locked
cargo test --doc --locked
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
cargo run --locked -- check verify     # panoptest runs its own suites
cargo package --locked --list | diff -u .github/package-list.txt -   # the files the .crate ships
```

CI ([.github/workflows/ci.yml](.github/workflows/ci.yml)) runs every one
of these on Linux, macOS and Windows with `CARGO_TERM_COLOR=always`, then
`cargo run --locked -- runs`. If your change reads tool output, run its
tests with `CARGO_TERM_COLOR=always` set too. On Windows, CI first makes
sure `python3` resolves (see Toolchain). On Linux, CI also:

- builds every target on Rust 1.88;
- runs `cargo deny check licenses bans sources` ([deny.toml](deny.toml)):
  run that too if you change a dependency;
- runs `check integrity` on `src/verdict.rs`;
- runs the Claude review's probe (`scripts/review-probe.py`) on every PR.
  It checks the managed policy the review writes, the review's action
  step, and every workflow's triggers, permissions, checkouts and pins,
  and fails if a `.claude/`, `.mcp.json` or `.claude.json` is tracked
  anywhere. It needs no secret. It reads the workflows line by line, with
  no YAML parser: a lint against careless edits, not a guarantee, which a
  workflow in a shape it does not expect, deliberately or not, can pass.
  The boundary is review before merge: the `review` environment deploys
  only from `main`, so a maintainer reads every workflow diff before
  merging; each `review-probe` run waits for the repository admin, who
  reads the workflow diff before approving; and a fork's run gets no
  secret. On a pull request that changes the review's posture (a
  workflow, the probe, a config path the review restores from main, or
  the root REVIEW.md), CI also runs one Claude session under the
  review's policy, over a careless configuration planted in the runner's
  user settings, and checks its record. That
  needs the review's token, a secret of the `review-probe` environment:
  each such run waits until an admin approves it, and the admin reads the
  workflow diff before approving. Such a pull request from a fork or from
  Dependabot is carry-only. GitHub passes a fork's run no secret (keep the
  private repository setting "Send secrets to workflows from pull requests"
  off), and the token is not a Dependabot secret. A maintainer carries the
  change in a branch of this repository; a push onto a fork's branch is
  still a fork's run.

`ci-gate` passes only when every other CI job succeeded, so it is the job
to require. It is the required check only once a branch ruleset requires
it. RustSec advisories run nightly and never block a pull request.

The `cargo package` line is CI's `package` check, which runs on Linux.
Commit first: cargo refuses to list while a file it would package is
uncommitted. If your change adds, removes or renames a file under `src/`,
or changes `include` in `Cargo.toml`, commit it, then regenerate the
snapshot with `cargo package --locked --list > .github/package-list.txt`
and commit that too. The snapshot is of a clean git checkout, so it lists
the `.cargo_vcs_info.json` that cargo adds only there.

### The self-hosting gates

panoptest's own [panoptest.toml](panoptest.toml) registers its suites, and
the built binary runs them:

- `cargo run -- check verify` runs `self-tests`, `self-e2e` and
  `self-attribution-table` (the table for
  `scripts/mutants-attribution.py`; needs `python3`). It must read `MET`.
- `cargo run -- check integrity --param file=src/verdict.rs` adds a
  mutation sweep of one file (CI runs it on Linux). Pass any
  `file=src/<file>.rs` to sweep a file you changed.
- **Every change under `src/` is mutation-tested on the lines it changes**,
  and a surviving mutant blocks it:

  ```console
  git diff origin/main... -- 'src/*.rs' > target/mutants.diff
  cargo run --locked -- run self-mutants-diff --param diff=target/mutants.diff
  ```

  It must read `met`. A diff with nothing to mutate (no `src/*.rs` change,
  or a comment- or test-only one) reads `instrument_error` with one of
  three messages in the run's logs; [AGENTS.md](AGENTS.md#mutation-testing)
  lists them, and how to handle a missed or timed-out mutant.

### What a pull request carries

- **A bug fix carries its proof.** Its regression test fails on the code
  before the fix. Say in the PR that you checked.
- **Quote the evidence.** Name each command you ran and its final line
  (nextest's `Summary`, panoptest's `MET`).
- **Every user-visible change gets a line** under `## [Unreleased]` in
  [CHANGELOG.md](CHANGELOG.md).
- **Contract surfaces change additively only**: the exit-code meanings, the
  registry format (`schema = 1`), the verdict and `reason` strings, the MCP
  tool names, input schemas, structured results and byte caps, and the
  refusal codes `root_mismatch` and `branch_mismatch` are frozen until 1.0.
  The results of `get_metrics`, which are experimental, and the MCP protocol
  layer, which comes from a library, are not (README, "Stability"). An
  addition is named in the CHANGELOG and pinned by a test.

### Approval

Every pull request into `main` needs the approval of the maintainer, who is
the code owner of the whole repository ([.github/CODEOWNERS](.github/CODEOWNERS)).
This includes the pull requests that AI agents open from the account
[@tayne-bot](https://github.com/tayne-bot). The agents review and test a
change before the maintainer sees it. Their review does not replace the
approval. Only the maintainer can merge without one, for example an urgent
fix or a pull request of their own.

A push that changes the diff cancels the approval. So can a change of the
base branch.

A pull request may build on another open pull request only if it needs that
change. Merge the lower one first.

## Parser fixtures

The fixtures under `tests/fixtures/` are byte-exact, **real captures** of
each tool's output. Each directory's `README.md` records the tool version,
the OS, the date, the exact command and its exit code (see
[tests/fixtures/cargo/README.md](tests/fixtures/cargo/README.md)). Do not
hand-edit a capture; recapture it, and update the README. A synthetic
fixture is allowed only when the case cannot be reproduced, and its README
says so. Bumping a tool pin re-captures the fixtures it affects.

## Reporting bugs and security issues

Open an issue with the bug template; it asks for `panoptest --version`, your
OS, the tool versions and `panoptest show <run> --json`. Report security
issues privately, as [SECURITY.md](SECURITY.md) describes, not in a public
issue.

Everyone taking part is expected to follow the
[Code of Conduct](CODE_OF_CONDUCT.md).

## Licensing

panoptest is licensed under either of the Apache License, Version 2.0 or the
MIT license, at your option. There is no contributor licence agreement.
As the [README](README.md#contribution) says:

> Unless you explicitly state otherwise, any contribution intentionally
> submitted for inclusion in the work by you, as defined in the Apache-2.0
> license, shall be dual licensed as above, without any additional terms or
> conditions.
