# `panoptest assess`: how strong is this test suite, and what would a sweep cost?

> Status: **accepted** (2026-12-13). Proposed 2026-11-18 and revised after
> two adversarial review rounds (see "Review round 1" and "Review round
> 2"); the round-2 fixes were not themselves reviewed. The maintainer
> adopted every recommendation, D1(a) through D6(a), set M2's N at 52, and
> settled the points the Phase 1 review raised (see "Phase 1 review"),
> among them M2's size limit, reset to the measured +45.6%. The other
> measurement-gate thresholds are still open. Line numbers point
> at the code on `feat/declared-counts` at `f9bc271`, which stacks on the
> unmerged metrics ledger (PR #28).

## Why

Two questions come up whenever panoptest meets a codebase, and nothing
answers either one today:

1. **"What would a full mutation sweep cost here?"** AGENTS.md carries the
   answer for this repository as folklore ("a whole-file sweep of
   `store.rs` or `mcp.rs` costs over ten" minutes; 313 mutants took about
   30 minutes serially and about 5 at 8 jobs). An agent choosing between
   a diff sweep and a whole-file sweep, or a person deciding whether to try
   panoptest on their crate, has no number to go on.
2. **"How strong is this test suite, file by file?"** `panoptest metrics`
   answers a different question, "has panoptest been helping?" (gaps found
   and closed over time). Nobody can ask "which files are swept, against
   which content, with what result, and what is still unswept?"

The second question is also panoptest's adoption story for Rust
codebases other than its own two consumers: run it, get a per-file account
of what the tests catch.

## What it is

One new experimental CLI command, in phases (see Phases):

```console
panoptest assess --suite <mutation suite> [--param K=V]... [--json]
```

`--suite` names a registered suite with `parser = "mutants"` whose argv
starts `cargo mutants`. Its rendered argv defines the scope: the report
describes *that suite as rendered*, never "the codebase" in the abstract.
`--file` takes a glob (`--file 'src/parsers/*.rs'` lists 4 files), so a
`{file}` param can scope one file or many. A suite with no file selector
(e.g. a new `self-mutants-all`, `cmd = ["cargo", "mutants",
"--test-tool=nextest"]`) assesses everything it would sweep.

Output, per file in scope:

| column | source |
|---|---|
| mutants now | `cargo mutants --list` over the suite's argv (no build) |
| last complete sweep | the newest ledger sweep that was **complete** for the file (below): when, git head, suite |
| freshness | `current`, `changed since` (with what changed) or `unknown`; see "Freshness" below |
| caught / missed / unviable / timeout | that sweep's per-file counts |
| partial evidence | the number of later `partial` sweeps that touched the file, and the flag that made each partial |
| open gaps | the ledger's open gaps for the file, by name (no grouping by function in v1: gap names carry no function field) |
| estimate | for files never completely swept, or `changed since`: a time range (below) |

Then a short footer of the data limits that apply, each one line:
partial-only files; sweeps run with jobs > 1, whose catches can include
load-induced failures (AGENTS.md, "Parallel sweeps"); ledger entries from
before the per-file fields existed.

**No headline score** (D3). The text output prints counts, never a
caught/total ratio.

### Complete vs partial sweeps (D6)

Three kinds of option shape a sweep, and the plan treats each
differently:

- **File selectors.** Options that choose whole files or packages:
  `--file`/`-f`, `--exclude`/`-e`, `--package`/`-p`, `--workspace`, and
  the location options `--dir`/`-d` and `--manifest-path`; in the config
  file, `examine_globs` and `exclude_globs`. A glob or a package can drop
  a file but never part of one, so these never make a sweep partial for a
  file it tested. They leave the comparison key.
- **The mutant set.** Options that test fewer of a file's mutants than
  the file selectors alone would: `--re`/`-F`, `--exclude-re`/`-E`,
  `--shard`, `--in-diff`/`-D`, `--iterate`, `--check`, and
  `--baseline skip` (every mutant reads caught), and the debugging option
  `--Zmutate-file`, which lists one file's mutants and tests none. The
  config file does the
  same with `examine_re`, with no argv flag
  (`cargo mutants --emit-schema config`). A suite that sweeps one named
  mutant (`--file {file} --re {mutant}`) is this case. A sweep with any
  of these is **partial** for the file, with the offending option or
  config key recorded.
- **The suite's definition.** Options that change which tests run or
  which mutants exist: anything after `--` (`-E binary(…)`),
  `--test-workspace`, `--test-package`, `--features`, `--all-features`,
  `--no-default-features`, `--cargo-arg`/`-C` (it reaches every cargo
  invocation, test runs included, so `-C=--lib` narrows the tests),
  `--cargo-test-arg`, `--error`, `--skip-calls`, `--skip-calls-defaults`,
  `--profile`, `--cap-lints`, `--copy-vcs` and `--gitignore`; and in the
  config file their twins (`additional_cargo_test_args`,
  `additional_cargo_args`, `test_package`, `test_workspace`, `features`,
  `all_features`, `no_default_features`, `error_values`, `skip_calls`,
  `skip_calls_defaults`, `profile`, `cap_lints`, `copy_vcs`,
  `gitignore`) and `exclude_re`, the repository's standing exclusions.
  These are part of the suite's *definition*, not a partial sweep: a
  suite that turns on a feature can be the only way to sweep a crate
  whose code sits behind it. They go into the comparison key instead.

`--test-tool` is part of the definition too: nextest runs no doctests,
so a mutant caught only by a doctest under `cargo test` is missed under
nextest, and the two tools' results never stand in for each other.

Every other option is an execution or output option: jobs, timeouts,
shuffling and sharding, output, colour, logging, and
`--config`/`--no-config` (whose file's content id joins the key anyway).
cargo-mutants reads four environment variables (`CARGO_MUTANTS_JOBS`,
`CARGO_MUTANTS_OUTPUT`, `CARGO_MUTANTS_TRACE_LEVEL` and
`CARGO_MUTANTS_MINIMUM_TEST_TIMEOUT`); none of them narrows a sweep.

**The comparison key** is the suite name plus its argv with file
selectors and execution options (`--jobs`/`-j`, `--timeout`,
`--timeout-multiplier`, `--build-timeout`, colour and
output options) removed, plus the content id of the effective mutants
config file (D6 below; `--config <path>` or
`<workspace>/.cargo/mutants.toml`). A sweep's result only replaces an
earlier one with the same key. Jobs never splits the key: `--jobs {jobs}`
and `CARGO_MUTANTS_JOBS` are the same setting. Never `completeness`
standing in for `argv` in `same_scope` (`src/metrics.rs:893`).

**Parsing.** Options take every spelling cargo-mutants accepts:
`--opt v`, `--opt=v`, and short forms with attached values (`-j8`,
`-fGLOB`). A table of which options take a value keeps a value such as
`src/x.rs` from being read as an option. `--` is respected the way
`mutants_options` and `locate_args` already do. The effective config is
parsed with the `toml` crate already in use. A config key the classifier
does not know makes the sweep partial (D6(a)). Nextest's own
`default-filter` in `.config/nextest.toml` also narrows tests: its file
content id joins the comparison key (in Phase 2, where the key is first
used; Phase 1 records the id on every run's `timing`).

### Freshness

`current` means "a sweep now would test the same mutants against the
same tests", not just "this file is unchanged". A file is `current` only
when all of these equal what the sweep recorded:

- the file's content id;
- the effective mutants config's content id;
- the cargo-mutants version (`outcomes.json` records
  `cargo_mutants_version`; a new version adds operators, AGENTS.md
  "Mutation testing");
- the file's mutant count from `--list` now, against the sweep's
  `generated`.

Otherwise it is `changed since`, naming what changed. Separately, the
report says whether the tree changed since the sweep (`Sweep.tree`
already holds the fingerprint): a test edited or deleted in another file
changes results without touching this one, so "tree changed" is shown,
never hidden, though it does not by itself make a file stale. A file
outside the fingerprint's subtree (the config root, `src/metrics.rs:446`)
has no content id: its freshness is `unknown`, never `current` or
`changed since`.

## How the estimate works

**Mutant count.** panoptest runs the suite's rendered argv with `--list`
spliced in at a fixed point before any `--`, in the suite's cwd, with the
suite's env plus `CARGO_TERM_COLOR=never` (CI sets `always`, which puts
ANSI codes in the descriptions; a second `--colors` would make
cargo-mutants exit 1). It builds nothing and writes nothing (no
`mutants.out`). It runs under a new bounded runner that returns the exit
status and the stderr tail: the existing `run_bounded`
(`src/metrics.rs:368`) is private, returns `None` for every non-zero
exit, and drops stderr. Time limit: 60 s, revisited by M3. Plain `--list`, not `--list --json`: on a large
consumer workspace (about 12k mutants in about 300 files) plain `--list`
prints about 1.4 MB in about 1 s, `--json` about 25 MB in about 6 s. Plain `--list` prints the
same `path:line:col: description` lines as the `*.txt` files, which
`split_mutant` already parses (the surface `src/parsers/mutants.rs:11-13`
chose as least likely to drift). Edge cases:

- Exit 0 with empty stdout is **zero mutants**, not a failure. That is
  what `--in-diff` prints for "Diff file is empty", "Diff changes no Rust
  source files" and "No mutants to filter" (stderr says which).
- An argv that holds an option changing `--list`'s output is refused
  (usage error): `--list` (cargo-mutants exits 1 on a repeat),
  `--list-files`, `--json`, `--diff` (multi-line diffs in stdout, whose
  code lines would parse as mutants), `--line-col` (`=false` drops the
  `line:col` that `split_mutant` needs) and `--colors`.
- Any non-zero exit from `--list` is reported, not mapped: the report
  prints with `counts: null`, cargo-mutants' exit code and its stderr
  tail. Exit codes do not tell a bad suite from a bad environment
  (`--manifest-path /nonexistent` exits 1; a missing `--in-diff` file
  exits 6).
- A non-`cargo mutants` argv (a wrapper script) is refused with a usage
  error naming why.

**Precedent for the splice.** panoptest already rewrites a registered
argv: the nextest parser removes `-P`/`--profile` and splices in
`--tool-config-file` and `--profile` (`src/parsers/nextest.rs:110-167`),
and the rewritten argv is what gets recorded (`src/cli.rs:487-496`). The
`--list` splice follows it: one fixed splice point, named in the README.

**Cost model.** Measured on this repository's stored sweeps, each
`outcomes.json` `phase_results` duration is that child process's wall time
*under contention*: at jobs 1, (sum of durations) / (wall − baseline) is
0.98; at jobs 8 it is 7.4–7.6, i.e. occupancy, not speedup. Lost speedup
shows up as higher per-mutant cost instead (unviable mutants: median 0.3 s
at jobs 1, 17–25 s at jobs 8), and each worker pays a cold first build
(per-mutant maximum 35–44 s). So the model is fitted **per jobs setting**,
from wall time, not from summed durations:

- `wall ≈ baseline + setup(jobs) + N / rate(jobs)`, where `setup` (copy
  plus cold build per worker) and `rate` (mutants per second after setup)
  are fitted per **pool**: the run's test scope and its jobs setting.
  Per-mutant cost depends on which tests run: `-p` package tests and
  `--test-workspace=true` differ by orders of magnitude, and by default
  cargo-mutants runs only the mutated package's tests, so the package or
  files a sweep chose matter as well as the definition. Pools are derived
  when reading, from each run's recorded argv, working directory, config
  ids and per-package counts (Data, below); Phase 3 fixes the grouping.
  Partial sweeps count toward the pool of their test scope, so diff sweeps
  of `self-mutants-diff` calibrate `self-mutants`, which runs the same
  tests.
- Fewer than 3 sweeps in the pool: the estimate says `insufficient data
  (n sweeps at jobs j)` instead of extrapolating across pools.
- The range comes from the spread of the fitted rate across those sweeps,
  printed with the number of sweeps it rests on, e.g. `~14–22 min at 8
  jobs (from 9 sweeps)`. Never a single number.
- The jobs setting per sweep is read at record time from the
  *effective* environment: the process env merged with the suite env,
  then `--jobs`/`-j` in argv, which wins. AGENTS.md's workflow sets
  `CARGO_MUTANTS_JOBS` in the inherited shell, so `RunRecord.env_names`
  (the suite env only) does not show it. The `debug.log` "Copied source
  tree" count is not used: it includes the baseline copy (8 lines in this
  repository's stored `self-mutants-diff` runs).

**Cold start** (no usable sweep in the ledger): the count is printed and
the estimate says `unknown: no sweep recorded at jobs j yet`. Whether
panoptest should run a sample sweep itself is D2.

**Not evidence.** An estimate carries no verdict, never feeds a gate, and
never changes an exit code.

## Data: what the ledger gains (D1)

The report needs per-file results that outlive pruning and worktrees, the
same reason the ledger exists (`docs/design/metrics-ledger.md`, "Why").
Each ledger `Sweep` entry (`src/metrics.rs:565`) gains, additively:

- `files`: per file, `{generated, caught, missed, unviable, timeout}` and
  the first 12 hex digits of its content id at sweep time (`short_id`; 48
  bits within one file's history). `assess` applies `short_id` to both
  sides of the compare, so an id stored whole still matches. Counts come
  from the four `*.txt` files, the same source as the verdict:
  `ParseOutcome::Mutants` gains the unviable lines it drops today
  (`src/parsers/mutants.rs:78-83`). Not from `outcomes.json`, so the
  per-file counts always sum to the verdict's.
- `completeness`: `complete`, or `partial` with the flag that made it so
  (D6).
- Content ids: `fingerprint` (`src/metrics.rs:458`) returns its merged id
  map (the index id, overridden by `hash-object` of the working tree for
  modified or untracked files, `:471-518`), not raw `ls-files -s` ids.
  `assess` computes current ids the same way. Paths are joined through
  `workspace_prefix` and the config-root offset: the fingerprint's paths
  are relative to the config root (`src/cli.rs:542`), gap names and
  `--list` paths to the workspace (`src/cli.rs:530-541`,
  `src/metrics.rs:270-281`).

Each `Sweep` also records the cargo-mutants version and the effective
config's content id (Freshness).

Timing goes on `Entry`, not `Sweep`, so it is kept for runs that write
no `Sweep`: the raw inputs a pool is derived from — the run's argv and
working directory, the content ids of the mutants config and of
nextest's `.config/nextest.toml`, the jobs setting, and per package a
count and a sum of seconds (by default cargo-mutants runs the mutated
package's tests, so this says whose tests ran when an `--in-diff` or
`--re` argv cannot) — so a timeout-killed sweep, which has no `Sweep`,
still lands in its pool, and a later pool definition loses nothing that
was recorded; then baseline seconds, wall seconds, mutants tested, and
per outcome class a count and a sum of seconds (sums pool across sweeps;
quartiles do not). Seconds are stored to the millisecond. A sweep killed
by the suite timeout records its timing with `complete: false`: such
sweeps are the longest, and dropping them biases the estimate low.
`missed`/`caught` lists are still never written for a run
`observations_count` rejects (`src/metrics.rs:662-684`).
`outcomes.json` is read only for timing, after the verdict is decided; a
missing one (the zero-mutants case, `src/parsers/mutants.rs:12`) leaves
timing out, never an error.

Older binaries ignore the new fields: `Entry` and `Sweep` have no
`deny_unknown_fields`, and `read_lines` accepts `v == 1`
(`src/metrics.rs:1074-1086`). The gap update rule reads only `missed`,
`caught`, `missed_at`, `caught_at`, `baseline_skipped`, `argv` and `tree`
(`:814-940`), so it is untouched; the ever-missed filter on `caught`
(`:672-678`) stays. The metrics surface is unreleased (CHANGELOG
`[Unreleased]`) and experimental, so the format can change now without a
migration.

## What a first report costs

**Nothing already stored can fill the report.** The fields above exist
only from Phase 1 on, and there is no history to backfill them from:

- The ledger keeps per-sweep totals by name (missed mutants in full,
  caught ones filtered to gaps ever missed), not per-file caught, unviable
  or timeout counts.
- The run store prunes to `[retention] runs` (20 by default,
  `src/config.rs:20`), counting every run, and goes with the worktree.
  When the ledger was designed, a consumer's main checkout held a few
  dozen stored runs and not one was a mutation sweep (`metrics-ledger.md`, "Why").
  Importing whatever happens to survive would give a report that depends
  on which worktrees were cleaned up, so it is not proposed.

So a report on any codebase needs a full sweep run after Phase 1 ships.
That is the expensive part. Diff sweeps on every push add timing at no
extra cost, to the pool of their test scope and jobs setting (a small diff
sweep is dominated by setup, so it calibrates `setup` better than `rate`).
They add no per-file results to a file-scoped suite's report: they belong
to their own suite and are partial. For
scale (not a measurement; AGENTS.md's 313 mutants in about 30 minutes
serially and about 5 at 8 jobs, applied to this repository's 1,017
mutants): about 1.5–2 hours serially, or about 15–20 minutes at 8 jobs.
A large consumer workspace has about 12k. Phase 2's README text must say
plainly: a first `assess` on a new codebase reports "never swept" for
every file until a full sweep runs.

**Sweeps outside a git checkout leave nothing lasting.** A consumer that
runs its per-PR diff sweeps on a build machine whose synced trees have no
`.git` writes them to a tree-local ledger that the next sync deletes.
Until a follow-up records metrics from such machines, a report there
reflects only sweeps run in a git checkout, and so does gate M1: M1 runs
its sweeps in a git checkout or waits for that follow-up.

## Decisions for the maintainer

Decided 2026-12-13: the maintainer adopted each recommendation, D1(a)
through D6(a). The options not taken stay below as the reasoning.

### D1. Where the report's data lives

- **(a) Extend the ledger** (recommended). *Pros:* durable, shared by every
  worktree, already holds gaps and tree fingerprints; one source for
  `metrics` and `assess`. *Cons:* the ledger grows (gate M2); metrics must
  have been on for sweeps to be recorded. *Regret:* low while the format
  is experimental. *Door:* two-way until metrics leave experimental.
  *Impact:* `src/metrics.rs` writer and reader, `src/parsers/mutants.rs`.
- **(b) Read the run store only.** *Pros:* no format change. *Cons:* lost
  with the worktree, and pruning counts every run, so sweeps are evicted
  by ordinary test runs; the report would silently forget. *Regret:* high.
- **(c) `assess` runs its own sweep.** *Pros:* self-contained.
  *Cons:* hours of compute behind a read command; duplicates `run`.

Under (a), `assess` reads the ledger whether or not recording is on,
following `locate_dir`'s rule ("reading history does not depend on the
switch", `src/metrics.rs:119-120`), as `panoptest metrics` does. With
recording off and no history it reports "never swept" and says how to turn
recording on. It filters entries by `owner_for` and `other_repos`, so a
shared `dir` never mixes in other repositories' files or timings.

### D2. Cold-start estimate: should `assess` run a sample sweep?

- **(a) Read-only, say "unknown"** (recommended for v1). *Pros:* `assess`
  executes nothing beyond `--list`. *Cons:* the onboarding case gets no
  time estimate. *Regret:* low; (b) can come later. *Door:* two-way.
- **(b) `--sample K`: run 1/K of the scope** as an ordinary stored run,
  with `--shard 0/K --sharding round-robin` spliced in. *Pros:* a real,
  local calibration. *Cons:* a second argv splice; a sample's counts must
  never read as the file's result (it is `partial` by D6 anyway); and a
  small sample is dominated by setup (cold builds per worker), so it
  calibrates `setup` well and `rate` poorly. *Regret:* medium. *Door:*
  one-way once on MCP (D4).

### D3. A headline score or not

- **(a) Counts only, no ratio in text** (recommended). *Pros:* a mutation
  score invites gaming: an `exclude_re` entry or an equivalent mutant
  moves it without any test getting stronger, and AGENTS.md already
  forbids exclusions added to turn a gate green. *Cons:* people will
  compute it from `--json` anyway; a launch post wants one number.
  *Regret:* low. *Door:* two-way (adding a score later is easy; removing
  one people compare repositories by is not).
- **(b) Print a score.** The reverse of each point above.

### D4. CLI only, or MCP too

What MCP freezes (README "Stability"): tool names, parameters, response
shapes and the 8192-byte caps. `get_metrics` is the precedent only for its
**response shape** being experimental; its name, parameters (`root`,
`since`) and cap are frozen. So a `get_assessment` tool freezes its name
and parameters the day it ships, and a per-file report for a workspace of
about 300 files will not fit in 8192 bytes without trimming (as `metrics::fit`
does for `get_metrics`, `src/mcp.rs:1390`).

- **(a) CLI first; MCP in a later release, from its own reviewed plan**
  (recommended). That plan fixes the parameters (and keeps D2(b)'s
  `sample` off MCP unless D2(b) is adopted) and designs the cap and
  `*_total` handling first. *Pros:* the CLI output settles on real use
  before a frozen name and parameter list exist. *Cons:* agents choosing a
  sweep scope mid-task, the strongest use case, wait. *Regret:* low.
  *Door:* two-way for the CLI; one-way for the MCP name and parameters.
- **(b) Both at once.** *Cons:* freezes a parameter list before any real
  use; the cap design is unsettled.

### D5. Name and placement

- **(a) A new top-level `assess`** (recommended). `metrics` answers "has
  panoptest helped?"; `assess` answers "how strong is this suite now?".
- **(b) `panoptest metrics --files`.** *Cons:* blurs the two questions,
  and `metrics`' JSON is already read by others, experimental or not.

### D6. How strict the complete/partial line is

Round 2 split the question: mutant-set narrowing makes a sweep partial;
test scope joins the comparison key ("Complete vs partial sweeps"). What
remains is how unknown options and config keys are treated.

- **(a) Classify every option and config key; an unknown one makes the
  sweep partial** (recommended). *Pros:* matches the ledger's lean
  toward undercounting; a new option in a cargo-mutants bump reads
  partial until classified. *Cons:* the tables must be kept in step with
  `--help` and `--emit-schema config` on every pin bump (the same PR as
  the bump, which AGENTS.md already requires to run a full sweep); until
  then a real full sweep with a new harmless option shows partial.
  *Regret:* low (it errs toward "not swept"). *Door:* two-way.
- **(b) Deny-list** of known narrowing options. *Cons:* every new
  narrowing option silently counts as complete: partial evidence shown
  as a full sweep. *Regret:* high.

## Contract surfaces

- **Exit codes:** unchanged. `assess` exits 0 when it prints a report,
  missed mutants included (it is a read, like `metrics`, which always
  exits 0 when it prints, `src/cli.rs:649`). It exits 1 on panoptest's
  own usage errors (unknown suite, a non-`cargo mutants` suite, a refused
  option). If `--list` exits non-zero, the report still prints, exit 0,
  with `counts: null`, cargo-mutants' exit code and stderr tail in
  `--json`, and a first text line saying the counts are missing. Not 4:
  `instrument_error` means "no trustworthy verdict", and `assess`
  produces no verdict.
- **Registry:** no new keys.
- **Verdicts and `reason` strings:** untouched.
- **Metrics format and `assess` output:** experimental, outside the
  freeze, named in README "Stability" and CHANGELOG `[Unreleased]`.
- **MCP:** none in this plan (D4).

## Phases

1. **Ledger fields** (`files`, `completeness`, content ids, timing on
   `Entry`; unviable lines in `ParseOutcome`). Ships first so data
   accumulates. Gates M2 and M4.
2. **`assess` report**, text and `--json`, from the ledger, with counts
   from `--list`. Gate M3.
3. **Estimate** (per-jobs fit and range). Gate M1. Labeled
   `uncalibrated` until M1 passes.
4. **MCP**: a separate plan (D4).

## Measurement gates

Proposed thresholds; the maintainer sets the final ones. Results go in
this file under a dated "Measurements" section.

- **M1. Estimate accuracy.** At least 12 sweeps estimated first, with
  each pool's fit built only from earlier sweeps (so each pool first needs
  3 warm-up sweeps, which do not count toward the 12).
  - This repository: a small file, `store.rs`, `metrics.rs` and a
    whole-crate run, at jobs 1 and 8.
  - A large consumer workspace (sweeps in a git checkout), within its
    own rules: file and package sweeps, no whole-workspace run (about 12k
    mutants is about 20 hours at jobs 1 even at this repository's ~5.75 s
    per mutant), and jobs 8 only on crates its registry allows to sweep
    in parallel. Only unnamed, rounded results from it are recorded here.
  - *Threshold:* actual inside the range in ≥ 80% of sweeps, median
    absolute error of the midpoint ≤ 30%, **and** median range width ≤
    60% of the midpoint (without a width bound, a wide enough range
    always passes). *Below it:* stays `uncalibrated`, or is withdrawn.
- **M2. Ledger growth.** A synthetic year built on the ledger record's
  method (about 4 MB today), with a files-per-sweep distribution fixed
  before measuring: per-push diff sweeps at their observed sizes, per-file
  sweeps of 1–4 files (globs), and N whole-workspace sweeps of about 300
  files (a large consumer workspace), with N = 52 (one a week; the
  maintainer's pick, 2026-12-13). Content ids are high-entropy (about
  20 bytes each compressed), so the result hinges on N. *Threshold:* ≤
  +25% for the year, and `panoptest metrics` still answers in ≤ 0.5 s.
  *Above it:* store ids only for complete sweeps, or truncate them.
  **Measured (2026-12-13):** +76.3%, so the size leg failed; the time leg
  was inconclusive (0.50 s against 0.5 s, on a machine at load 6). The
  maintainer's decision: keep 12 hex digits of each file id and seconds to
  the millisecond; give `panoptest metrics` a read that skips the per-file
  results and timing; and **reset the size limit to the trimmed ratio**,
  measured again by the same method once those land. **Measured again:**
  +45.6%, now the size limit for this year (a change that grows it fails
  M2), and `panoptest metrics` answers in 0.40 s, so the time leg is met.
  Both measurements are recorded, each leg apart, under "Phase 1 review".
- **M3. `--list` cost on a large workspace.** Plain `--list` on a large
  consumer workspace (about 1 s by the review's measurement). *Threshold:* ≤ 5 s; above
  it, cache the list by tree fingerprint.
- **M4. Report fidelity.** For every recorded sweep, per-file counts sum
  exactly to the verdict's counts (a test, not a one-off check); and for
  10 real sweeps, `assess --json`'s per-file counts equal a count by hand
  from that run's `*.txt` files, paths included.

## Testing

- **New real capture:** plain `cargo mutants --list` on
  `tests/fixtures/both-colours-crate/` (cargo-mutants 27.1.0), plus the
  empty-stdout `--in-diff` cases, under `tests/fixtures/mutants/list/` with
  a README giving version, OS, date, command and exit code. `outcomes.json`
  timing is already captured in `all-caught/` and `missed/`; `timeout/` is
  synthetic and stays marked so. Windows path separators in `--list`
  output are unverified: capture on Windows before Phase 2 ships, or the
  README says it was not.
- **Pins:**
  - the splice puts `--list` before `--`; each refused option (`--list`,
    `--list-files`, `--json`, `--diff`, `--line-col`, `--colors`) is
    refused; a non-`cargo mutants` suite is refused; `--list` runs with
    `CARGO_TERM_COLOR=never` even when the caller's env says `always`;
  - empty stdout with exit 0 reads as zero mutants; a non-zero exit
    gives `counts: null` with the exit code and stderr tail, exit 0;
  - mutant-set cases read partial, each naming its cause: `--re`, `-E`,
    `--shard`, `--iterate`, `--check`, `--baseline skip`,
    `--in-diff`/`-D`, and the config key `examine_re`; an unknown option
    or config key reads partial;
  - file-selector cases (`-f`, `-e`, `-p`, `--workspace`, and the config
    keys `examine_globs` and `exclude_globs`) read complete and leave the
    comparison key;
  - definition cases (`-- -E …`, `--test-workspace`, `--features`,
    `-C=--lib`, `--error`, and their config twins) read complete but
    change the comparison key;
  - **positive pins on real suite shapes**, which must read complete:
    this repository's `self-mutants`, and shapes written for these tests
    (one package, `-p {package}`; one file with features; a package with
    a test filter after `--`; a file against the whole workspace's tests,
    `--test-workspace=true`; a package at a set `--jobs`); plus every
    option spelling (`--opt v`, `--opt=v`, `-j8`, `-fGLOB`;
    `--test-tool=nextest` as both consumers write it) and a value such as
    `src/x.rs` never read as an option;
  - `--jobs 8` and `CARGO_MUTANTS_JOBS=8` (in the inherited env, not the
    suite env) give the same key and the same recorded jobs setting;
  - an unstaged edit after a sweep reads `changed since`; an untracked
    file likewise; committing the swept content unchanged keeps it
    `current` (catches HEAD-tree ids used by mistake);
  - a changed mutants config, a different cargo-mutants version, or a
    different `--list` count each read `changed since`, naming the cause;
    an edit to another file reads `current` with "tree changed" shown;
  - path joins with a config root below the workspace root; a workspace
    file outside the config root reads `unknown`;
  - per-file counts sum to the verdict's counts;
  - a missing `outcomes.json` writes no timing and no error; a
    timeout-killed sweep records timing with `complete: false` and no
    `Sweep` lists;
  - the fit at its boundaries: 0, 1, 2 and 3 sweeps in a pool; a
    timeout-killed sweep lands in its pool through `Entry`'s recorded
    argv.
- Every phase: the full "Before every push" list, a diff-scoped mutation
  sweep that reads `met`, and the attribution check if run in parallel.
  `src/metrics.rs` is the largest mutant source here (309 of 1,017), so
  Phase 1 also gets a whole-file sweep of it.

## Out of scope

- Coverage-guided or line-coverage reports (no new tool dependency).
- Comparing repositories, or any cross-repository score.
- Languages other than Rust: `assess` needs cargo-mutants.
- Per-mutant matching across content changes. Freshness is per file in
  v1.
- Grouping gaps by function (gap names carry no function field).
- An exclusions footer: the reasons are TOML comments, which the `toml`
  crate drops, and `--no-config` removes other settings too, so comparing
  lists with and without it does not isolate `exclude_re`.

## Review round 1 (pre-implementation)

A fresh reviewer read the first draft against the code and cargo-mutants
27.1.0 (list commands only, no sweeps) and reported 3 MAJOR and 10 MINOR
findings. All are folded in above. The key claims were checked again
before folding: the README's MCP freeze, `ParseOutcome` dropping unviable
lines, the nextest argv rewrite, a consumer's suite shapes, and the
`--list` output sizes on a large consumer workspace (about 25 MB with
`--json`, about 1.4 MB without).

- **MAJOR — scope from `--file`/`--in-diff` misclassifies real suites.**
  A consumer's one-binary and one-mutant suites would have read as full
  sweeps; `--file` is a glob; `-D` was missing; `--baseline skip` was not
  excluded. → D6 and the complete/partial rule.
- **MAJOR — content ids from `ls-files -s` are index ids**, wrong for
  dirty trees, and the paths are relative to a different root. → ids from
  the fingerprint's merged map, joined through `workspace_prefix`.
- **MAJOR — D4 misstated the MCP freeze.** Only `get_metrics`' response
  shape is experimental; names, parameters and the 8192-byte cap are
  frozen. → D4 rewritten; MCP moved to its own plan.
- MINOR — `--list --json` is 18× larger and about 6× slower than plain
  `--list` on a large consumer workspace; empty stdout means zero mutants; a repeated
  `--list` exits 1; the call had no timeout. → plain `--list`, edge cases,
  `run_bounded`.
- MINOR — `phase_results` durations measure occupancy under contention,
  not cost; quartiles cannot be pooled. → a per-jobs fit on wall time,
  sums not quartiles.
- MINOR — per-file counts had no stated source, and M4 would have checked
  them against themselves. → counts from the `*.txt` files; M4 checks
  sums against the verdict.
- MINOR — timeout-killed sweeps write no `Sweep`, so their timing would be
  lost. → timing on `Entry`.
- MINOR — exiting 1 with metrics off contradicted `locate_dir`'s rule, and
  `owner_for`/`other_repos` filtering was missing. → D1 paragraph.
- MINOR — "panoptest runs a registered argv exactly as rendered" was
  false (the nextest rewrite). → the splice follows that precedent.
- MINOR — retention is configurable and counts every run. → corrected.
- MINOR — catches from jobs > 1 sweeps need the attribution caveat. →
  footer line.
- MINOR — the exclusions footer had no implementation path. → out of
  scope.
- MINOR — M2 depended on an unchosen files-per-sweep distribution. → M2
  fixes the distribution first.

The reviewer's answers to the draft's four review questions are folded in:
per-file data on `Sweep` is safe for the gap rule under the conditions in
"Data"; argv-based scope fails for a consumer's suite shapes (D6); a failed `--list` keeps
exit 0 with the gap made machine-visible; and `phase_results` durations
are wall time under contention.

## Review round 2 (the last one)

A second fresh reviewer read the revision against the code and
cargo-mutants 27.1.0 (`--help`, `--emit-schema config` and `--list` only)
and reported 2 MAJOR and 7 MINOR findings, all folded in above. Checked
again before folding: `--list --no-config` gives 1,018 mutants against
1,017; the config schema's keys; `-C`'s help text; a consumer
registry's feature-gated suite and its limits on parallel sweeps. The
ANSI claim under
`CARGO_TERM_COLOR=always` is the reviewer's and was not re-checked.

- **MAJOR — `current` ignored everything but the file's own content.**
  The mutants config, a cargo-mutants upgrade, or a test edited elsewhere
  changes results with the file untouched. → "Freshness".
- **MAJOR — the config file narrows sweeps with no argv flag**
  (`examine_re`, `examine_globs`, `exclude_globs`, test-scope twins);
  round 1's fix was incomplete. → config parsed, keys classified.
- MINOR — `-C` changes test scope; option spellings (`=`, attached
  values) and value-taking options were unpinned; only negative cases
  were pinned. → `-C` moved to test scope; spelling table; positive pins
  on real suites.
- MINOR — D6 treated test scope as partial, so a suite that turns on a
  feature could never be complete; jobs split the comparison key. → test scope
  joins the key; jobs and execution options leave it.
- MINOR — the cost model contradicted the cost section (diff sweeps could
  not calibrate; timeout-killed sweeps had no argv to pool by). → pools by
  test-scope key and jobs, stored on `Entry`.
- MINOR — the jobs setting's source was unrecorded (the inherited
  `CARGO_MUTANTS_JOBS`). → effective environment at record time.
- MINOR — M1 was unmeetable on a large consumer workspace and had no
  range-width bound. → sweeps there sized within its rules; width
  threshold.
- MINOR — `run_bounded` cannot carry the exit mapping; exit 1 does not
  mean "bad argv"; `--diff`, `--line-col` and colour break parsing. → new
  bounded runner, no mapping, more refusals, `CARGO_TERM_COLOR=never`.
- MINOR — files outside the config root had no freshness rule. →
  `unknown`, pinned.

**Not reviewed.** Per AGENTS.md, review stops after two rounds. The
round-2 fixes above have not been read by a reviewer; the riskiest are
the option and config-key classification tables (which must be built
against 27.1.0's `--help` and `--emit-schema config`, and which a pin bump
must update), and the pool definition for the cost fit.

## Corrections while planning (2026-12-13)

Planning Phase 1 checked the option lists against cargo-mutants 27.1.0's
`--help` and found three errors, now fixed in "Complete vs partial
sweeps". D6(a) itself is unchanged. These corrections were not reviewed.

- `--package`/`-p` and `--workspace` were not classified, so under D6(a)
  every package-scoped suite would have read partial. They choose whole
  packages: file selectors.
- `--exclude`/`-e`, `examine_globs` and `exclude_globs` were listed as
  narrowing the mutant set (round 2's second MAJOR finding named the two
  config keys). They filter whole files, never part of one: file
  selectors.
- `--cargo-test-arg`, `--all-features`, `--no-default-features`,
  `--error`, `--skip-calls`, `--skip-calls-defaults`, `--profile`,
  `--cap-lints`, `--copy-vcs` and `--gitignore` were missing. They join
  the comparison key with the other definition options.

Building Phase 1 found one more: `--Zmutate-file`, which `--help` lists
apart from the other options. It lists one file's mutants and tests none,
so it narrows. `e2e_mutants_option_tables_cover_the_pinned_tool` caught it,
and now holds the tables to the installed tool's `--help` and config
schema.

## Phase 1 review (2026-12-13)

One fresh review of the Phase 1 diff found no MAJOR finding, seven MINOR
and two NIT. The maintainer decided the two that changed the design:

- **Timing recorded only a precomputed pool key**, which dropped the
  package or files a sweep chose and nextest's config; for a run killed
  by its timeout that key was all the ledger kept. → `timing` records the
  raw inputs instead (argv, working directory, the mutants and nextest
  config ids, jobs), and pools are derived when reading.
- **`--test-tool` was an execution option**, though nextest runs no
  doctests. → part of the definition, in the comparison key.

Fixed in place, each with a test shown failing on the code before it:

- the new experimental fields read leniently, so an entry a later release
  reshapes keeps its gap lists instead of being skipped whole;
- the mutants config, nextest's config and `outcomes.json` are read only
  from a regular file, without blocking, up to a cap (1 MiB for configs,
  256 MiB for `outcomes.json`), since they are read outside the suite's
  timeout;
- `-dX` and `-d=X` find the workspace (and so its config) as `-d X` does;
- the aliases `--regex`, `--examine-regex`, `--examine-re`,
  `--exclude-regex` and `--copy_git`, and the hidden `--no-copy-target`,
  read as their options; the e2e test probes that the tool accepts each;
- the comparison key keeps a repeated option's values in order;
- the inherited `CARGO_MUTANTS_JOBS` and a config root below the worktree
  root are pinned by tests.

Round 2 read the final diff: no MAJOR finding, four MINOR and nine NIT.
The maintainer decided:

- **Fixed:** `cargo_mutants` and `config` on a sweep read leniently too;
  a test pins that a symlinked config reads as its target (a shared
  config is often a link, and the tools follow it); only `Mutant`
  scenarios in `outcomes.json` count as tested; the visible
  `[aliases: …]` in `--help` are held to the alias table; a wrapper
  script's own `-d` is pinned as not read.
- **`timing` adds** per-package counts and seconds from `outcomes.json`
  (by default, whose tests ran, when an `--in-diff` or `--re` argv cannot
  say; under `--test-workspace` or `test_package` it names only the
  mutated package), and
  records `cwd` relative to the worktree root, as file paths are.
- **Left for Phase 2:** the comparison key gains nextest's config id and
  becomes an encoded list (two argvs can join to one string today).
- **Known gap:** a suite's environment values are not recorded: they can
  hold secrets. A suite that changes which tests run only through its env
  (`NEXTEST_PROFILE`, say) pools with one that does not.
- **The `killed/` capture** was retaken without the capturing user's home
  path (see its README). The earlier captures carry that path; that is for
  the release checklist.

A third, narrow round, which the maintainer allowed past AGENTS.md's two,
reads only what changed after round 2.

### Gate M2, first measurement (2026-12-13)

One synthetic year (365 days of 200 other runs and 50 sweeps, 52 of them
whole-workspace; 91,250 entries), written twice through the ledger's own
`append` and day recompression: once with the Phase 1 fields and once
without.

- **Size: failed.** Without, 8,268,391 bytes; with, 14,577,519: +76.3%
  against ≤ +25%. File content ids were 2.5 MB of the 6.3 MB added,
  per-package timing 1.2 MB, full-precision seconds about 1 MB. No trim
  alone or together reached +25%: 12-hex ids and millisecond seconds gave
  +46%.
- **Time: inconclusive.** `panoptest metrics --json`, median of five
  after a warm-up: 0.35 s without, 0.50 s with, against ≤ 0.5 s, at a
  load average of about 6.
- **Decided:** 12-hex file ids, millisecond seconds, and a summary read
  (`Fields::Summary`) for `panoptest metrics`, `get_metrics` and the
  ever-missed read each sweep's write makes; the size limit is reset to
  the trimmed ratio. A stated limit: the summary read does not validate
  the fields it skips, so a malformed line there (a hand-edited
  `"timing":1e400`, say) is skipped by a full read but counted by
  `panoptest metrics`. The second measurement, at the commit that holds
  these changes, is recorded below with each leg apart.

### Gate M2, second measurement (2026-12-13)

With the decided changes in (12-hex file ids, millisecond seconds, the
summary read), by the same method. The generator's only change is that
it calls panoptest's own `short_id` and `millis`, so its entries are
trimmed as `entry_for` trims them.

- **Size: the new limit.** Without the Phase 1 fields, 8,268,391 bytes
  (byte for byte the first measurement's); with them, 12,037,634: +45.6%.
  The size limit is reset to this: a change that grows this year past
  +45.6% fails M2.
- **Time: met.** `panoptest metrics --json`, timed once the one-minute
  load average had fallen below 5 (4.94 before the timings, 4.87 after).
  With the fields, six runs: 0.62 s (cold), 0.41, 0.41, 0.40, 0.39 and
  0.40 s; without: 0.35, 0.35, 0.33, 0.34, 0.35 and 0.35 s. The median of
  the five warm runs is 0.40 s with and 0.35 s without (0.41 s and 0.35 s
  over the first five), against ≤ 0.5 s. Peak memory is 204 MB both ways,
  down from 263 MB with the full read. The two summaries are identical
  apart from their directory.
- **Method changes, named:** six runs per version with the first listed
  as cold, and the generator's calls above.
- **Mutation gate:** `self-mutants-diff` over these changes read `met`
  (30 mutants: 27 caught, 0 missed, 3 unviable). The review's test fix
  that followed touches only tests and docs, and needs no sweep.
