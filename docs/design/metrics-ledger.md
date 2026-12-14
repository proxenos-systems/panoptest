# The metrics ledger: "has panoptest been helping, and how?"

> Status: **adopted** for the next release (experimental surface). Designed
> 2026-11-03. Line numbers point at the code as it was then.

## Why

A maintainer asked whether panoptest had really sped up development of a
large consumer with fewer regressions, or whether other process
changes were doing the work. Neither git history nor panoptest's own run
store could answer that:

- The consumer's main checkout held a few dozen stored runs, and none was
  a mutation sweep. The sweeps had run in `.claude/worktrees/*`, and each
  worktree's `.panoptest/` store was deleted along with the worktree.
- Retention pruning (`src/store.rs:722`) removes old runs by design.

The evidence existed and was thrown away. The ledger keeps a durable,
per-repository tally that outlives both pruning and worktrees.

## What it measures

Only what panoptest observed. The rules lean toward **undercounting**, but
`closed` has known overcount paths: see "Review round 1" below.

- **Runs by verdict and suite; instrument errors by reason.** For example
  `zero_selected` and `zero_mutants`: runs a naive reader would have
  called green.
- **Gaps.** A gap is a missed mutant, named
  `<cargo workspace, relative to the worktree>/<file>: <description>`.
  - The name has no line or column, so it survives code moving.
  - cargo-mutants names files relative to the cargo *workspace* root, not
    the suite's cwd. So panoptest asks `cargo locate-project --workspace`
    from where cargo-mutants will look, honouring `-d`, `--dir` and
    `--manifest-path`.
  - The cwd-prefix scheme in the first draft would have doubled paths for
    workspace members, and could merge two crates' `src/lib.rs` gaps.
- **Update rule.** For each gap a sweep observes:
  `open' = max(missed_now, old − caught_now)`.
  - A diff-scoped sweep that never generated a mutant leaves it open.
  - A sweep that catches one of two identical operators closes exactly
    one.
- **Kinds of closure,** checked in this order:
  1. `caught_other_scope`: a different suite name or templated argv. One
     consumer's suites range from `-E binary(...)` to
     `--test-workspace=true`.
  2. `unverified`: a fingerprint, or the mutant's position, is missing.
  3. `caught_unchanged`: same content, meaning a flaky test.
  4. `caught_elsewhere`: same scope, different content, but caught at
     another `line:col` than the last miss.
  5. `closed`: the same scope caught it at the same position on different
     content.
- **Headline counts** are of *distinct gap names*, so parallel worktrees
  alternating between an old and a fixed tree count one fix once.
  - `gaps.closed` is strict.
  - `gaps.closed_any_scope` adds catches by another scope after a content
    change.
  - Quote the two together: the strict count runs low by design.
- **Never counted as closed:**
  - sweeps run with `--baseline skip` (a red test reads every mutant as
    caught)
  - observations from `instrument_error` sweeps other than
    `mutant_timeout`
  - gaps that are never generated again (deleted, excluded or renamed)

**What it does not measure.** The counts show tests getting stronger, not
bugs prevented or time saved. A gap is a place a bug could hide, not one
that did. Answering the original question also needs a count of bugs that
escaped to main (proposed separately to the consumer: tag such fixes and
check whether panoptest's gates covered the code).

## Tree fingerprint

A closure needs evidence that the content changed. So before each
mutation sweep, panoptest digests the *content* of the config root's
subtree, minus `.panoptest`. Committing a dirty change leaves the digest
unchanged. A submodule or nested repository whose checkout differs from
the index counts by its path alone, so moving it to another commit
without staging the move leaves the digest unchanged too.

**How:**
- `ls-files -s` for index ids
- `diff-files` for the files that may differ
- `ls-files -o --exclude-standard` for untracked files
- `hash-object --stdin-paths` for those files
- `hash-object --stdin` (no `-w`) over the sorted listing

All calls use `--no-optional-locks`. It's plumbing only, because porcelain
`git status` and `git diff` silently refresh and rewrite the index. That
was checked: in a stat-dirty tree, `git status` changed the index mtime
and `diff-files` did not. A test pins it.

It's taken *after* the run id is released. Under MCP, the first stderr
line a supervisor reads must be the id; a test proves that a metrics
warning printed earlier would read as a refusal.

## Storage

- **Directory:** `<git common dir>/panoptest/metrics/`, shared by every
  worktree. Outside git it falls back to `.panoptest/metrics/`.
- **Overrides:** `[metrics] enabled` and `dir` (frozen registry keys), and
  `PANOPTEST_METRICS` and `PANOPTEST_METRICS_DIR` (experimental). The
  environment wins, key by key. An in-tree directory outside `.panoptest/`
  is refused: it would dirty every later run.
- **Files:** one `YYYY-MM-DD.jsonl.gz` per UTC day of writing.
  - The live day grows one gzip member per entry, with a single append
    write.
  - At the first write of a new day, days two or more old are
    recompressed in place as one stream, marked by a gzip header comment,
    written to a temp file and renamed. A day holding damage is left as
    written, so its damaged bytes and their count survive.
  - Readers decode member by member and resync past a torn write.
- **Why every file is gzip.** A plain live file beside gzipped closed days
  would make plain `grep` silently see only the last two days. Per-entry
  members alone compress only 1.6×, which is why closed days are
  recompressed.
- **Why the caught list is filtered.** Each sweep's caught list keeps only
  gaps the repository has ever missed; the full list runs to thousands
  per sweep.

## Review findings folded in (pre-implementation)

An adversarial review of the plan, against the cargo-mutants 27.1.0
source and this code, found:
- the workspace-relative paths (above)
- the duplicate rule over-closing under `--in-diff`
- alternating worktrees inflating closures
- catches by other scopes and with `--baseline skip` being counted as
  fixes
- test runs writing into this repository's own ledger: scratch repos sit
  under `target/tmp`, so every test helper now sets `PANOPTEST_METRICS=off`
- `git diff` refreshing the index
- torn lines corrupting the next entry

## Review round 1 (post-implementation)

A fresh reviewer read the branch diff. Here is how each finding was
resolved:

- **Windows-unsafe tests (blocker):** the path-resolution tests used
  POSIX literals, so they would fail on Windows. They now build on a
  real, resolved scratch directory.
- **Diff-scoped catches (maintainer decision: any-scope only).** An
  `--in-diff` sweep covers different mutants each run under the same
  argv. Its catch may therefore be a different occurrence of the same
  gap name, so it never counts as strict `closed`. After a content
  change it counts in `closed_any_scope`.
- **Missing evidence (maintainer decision: correct the docs now, fix the
  logic later).**
  - `closed` compares whole-tree content with the last miss. So a flaky
    catch after an unrelated edit counts, and so does a catch whose
    intervening evidence was lost (a timed-out sweep, or a damaged or
    deleted day).
  - Deleting history moves counts in both directions.
  - The overclaims in the code docs and README are corrected.
  - The refinement comes later, with the snapshot: same-scope runs
    without observations clear the last-miss tree, so a later catch reads
    `unverified`.
- **Clean filters (maintainer decision: keep them, and document it).**
  `hash-object` runs clean filters, so git-lfs may cache a changed LFS
  file in its own store, exactly as the `git status` panoptest already
  runs does. The "no objects written" claim now says "no git objects".
  `--no-filters` was rejected: it would make the fingerprint change when
  filtered files are committed or touched.
- **Fixed as bugs, each with a test shown failing first:**
  - replay ordered RFC 3339 *text*, which misplaced sub-second stamps;
  - time-to-close could go negative for overlapping sweeps (it now runs
    from the finding sweep's start);
  - a non-ASCII head panicked the compact text;
  - a non-UTF-8 `PANOPTEST_METRICS_DIR` was silently treated as unset;
  - `fit` could not honour the 8192-byte cap on pathological ledger
    contents.
- **Other fixes:**
  - git and cargo queries are now bounded (30 s each).
  - A recompression failure no longer says "not recorded".
  - A temp file renamed by a concurrent pass no longer fails the pass.
  - The compact text's "--json lists them all" hint is corrected.
- **Predicted surviving mutants:** these were already found and killed by
  the diff-scoped sweep before the review's results arrived.
- **Off by default (raised afterwards; maintainer decision: off, with
  `init` opting in).** Recording on for everyone would write local
  history into every upgraded user's `.git` unasked. That history holds
  folder paths, branches, commits and the suite's templated command line,
  which could carry a parameter's secret. So metrics are off unless
  `[metrics] enabled = true` or `PANOPTEST_METRICS=on`; `panoptest init`
  writes the former, visibly. With metrics off, no other metrics setting
  is read, so nothing about one is reported.
- **Rolling out to an existing consumer.** Panoptest 0.5 and earlier
  refuse a registry with a `[metrics]` table. Upgrade every machine that
  runs the registry before adding it, or start with the environment
  variable, which older versions ignore.
- **A moved repository (raised afterwards; maintainer decision: filter
  only shared directories).** Entries are keyed by the absolute path of
  the git common dir, so a move hid all history.
  - In the repository's own directory (its git dir or run store) every
    entry now counts.
  - A shared `dir` still filters by path, and reports `other_repos`, so a
    move is visible there, never silent.
  - A root-commit identity was rejected: with several root commits it
    varies by branch, so different worktrees of one repository could
    disagree.

## Review round 2 (the last one)

The same reviewer confirmed every round-1 resolution against the code,
and found four nits. All four are fixed:

- **`+`-signed day names.** `time` parses a signed year, so a stray
  `+2026-11-03.jsonl.gz` was read as that day, and the rebuilt path then
  failed every read. Day names must now match the date exactly. A test
  shows the old parser failing.
- **Docs.** The README now names lost evidence alongside flaky catches,
  and the in-diff rule is documented where the kinds are defined.
- **A needless warning when metrics are off.** The switch is read first;
  when off, no other setting is read. A test shows the old order failing.
- **The output read was not bounded.** A grandchild holding the pipe
  could outlive the 30 s bound; the output now arrives over a channel
  with the same deadline. A test shows the old code waiting 5 s.

No third review round, per AGENTS.md: these fixes were verified by tests
and the mutation sweep, not reviewed again.

## The strict count, reconsidered (maintainer decision: position-matched)

The round-1 rule kept every `--in-diff` catch out of strict `closed`. In
the workflow it matters most for, that made strict `closed` read about 0:
both this repository and its main consumer sweep the diff on every push.
On this repository's own ledger, all 9 real fixes made during the review
read `closed_any_scope` only.

The rule that replaced it:
- Entries record each gap's `line:col` (`missed_at`, `caught_at`).
- Strict `closed` requires the same suite and argv, changed content, and
  a catch **at the position of the last miss**.
- The everyday loop (a sweep misses, a test is written, the same diff is
  swept again) catches the same mutant in the same place, because Rust's
  inline tests sit below the code they test. So it counts as strict.
- The reviewer's case is another occurrence of the same name elsewhere in
  the function. It fails the position check and reads `caught_elsewhere`,
  counted in `closed_any_scope` only.
- File and crate sweeps get the same tightening.
- Code that moved between the miss and the catch also reads
  `caught_elsewhere`: an undercount, as intended.

This change came after the last review round AGENTS.md allows. It's
verified by tests and the mutation sweep, not by another review.

## Review round 3 (a delta, at the maintainer's request)

A fresh reviewer read what changed after round 2: metrics off by default,
position-matched closures, the round-2 fixes, and the parallel-sweep rule
with its script. Here is how each finding was resolved:

- **The re-run command could test nothing and still pass.** `--re` takes
  a regex. Of 290 real mutant names, 124 matched no mutant ("Found 0
  mutants", exit 0), 12 matched every mutant, and 6 did not parse. The
  script now prints an escaped, anchored command per flagged mutant,
  using the characters Rust's `regex::escape` escapes. AGENTS.md requires
  the re-run to report exactly one mutant tested, and caught. All three
  flagged mutants of the final sweep were re-run this way: `3 mutants
  tested in 54s: 3 caught`.
- **The script missed load kills.** It now:
  - counts a nextest TIMEOUT or signal as load-sensitive whatever the
    test is called;
  - never lets `--aimed` suppress a flag;
  - reads only the failure list after nextest's final `Summary`, ignoring
    nested output from a failing e2e test;
  - exits 2 on any unreadable input.
- **Two `decode_members` mutants were killed only by nextest's
  slow-timeout cutting off a hang.** The resync now slices the remainder
  it searched (`&rest[at..]`). There is no index arithmetic left, so the
  read always moves forward and those mutants no longer exist.
- **Strict `closed` still overcounted two ways (maintainer decisions:
  guard deletions; document the parallel risk).**
  - **A deleted mutant's same-named sibling could slide into its
    `line:col`.** A gap now remembers how many occurrences the missing
    sweep generated; if fewer are generated at the catch, nothing is
    strict.
  - **A parallel sweep shares the serial sweep's scope.** Its jobs
    setting is an environment variable, not argv. This is documented
    alongside the attribution check, rather than keeping parallel catches
    out of strict, which would put strict back near 0 for anyone
    following the new rule.
- **A strict event's count included occurrences caught elsewhere
  (maintainer decision: split).** One catch now yields a `closed` event
  for the occurrences caught in place, and a `caught_elsewhere` event for
  the rest.
- **Tests:**
  - the place a catch is judged against is the *last* miss's;
  - nothing is written with metrics left unset;
  - each new rule's test was shown failing with that rule disabled.
- **The stdin feed is bounded** by the same deadline as stdout.

## A consumer's review, folded in upstream

A large consumer vendors the attribution script, and its review of it
raised four points that belong here:

- **Zero caught mutants read as a clean check.** A wrong or empty
  `mutants.out` printed `caught: 0 | flagged: 0` and exited 0. It now
  exits 2: "nothing to attribute".
- **The re-run command dropped the sweep's scope** (`-p`, `--file`,
  `--test-workspace`, `--features`, the tool's arguments after `--`). So
  a mutant that another crate's tests catch could read missed when re-run.
  (Maintainer decision: exact re-runs.) Given a panoptest run, the script
  now prints that run's own command from its `meta.json`, without
  `--jobs`, `--in-diff`, `--shard`, `--sharding`, `--iterate` or the
  sweep's own `--re` (cargo-mutants ORs every `--re`), in every spelling
  cargo-mutants 27.1.0 accepts, short-option clusters included. It knows
  which options take a value, so `-C -j2` keeps its `-j2`. A sweep run by
  hand still gets a bare command, labelled as needing the sweep's scope
  options.
- **The timing list matched deterministic tests,** and its comment
  claimed it did not: each fragment matches anywhere in the test's path.
  The comment is fixed. Narrowing the list was decided (maintainer
  decision: drop orphan, budget, cancel, liveness and stale), then
  reversed on measurement (maintainer decision). In the consumer's
  suite, about a third of the tests those five words alone name wait on
  sleeps, deadlines or timeouts; one cancellation test polls 300 × 10 ms.
  Dropping them would have let a load kill of such a test count (a few
  run on tokio's paused clock and cannot be), where keeping them costs a
  re-run per false flag. Only `wall_clock` is gone,
  because `clock` already matches it. A TIMEOUT or signal still always
  flags.
- **The overcount caveat named only `CARGO_MUTANTS_JOBS`.** `--jobs` in a
  suite's arguments loads the machine the same way, and the README now
  says so.
- **Not changed:** the script doesn't examine cargo-mutants' own Timeout
  outcomes. panoptest never reads such a sweep as all-caught: it is
  `instrument_error` (`mutant_timeout`).

## Measurements (gate before release)

**Setup:** a release build on an Apple-silicon Mac, measured read-only
against a large consumer's live checkouts (plumbing and
`locate-project`). Real gap names came from `cargo mutants --list` on one
of its crates (697 mutants, median line 97 bytes) in a `git archive`
export.

| | |
|---|---|
| Fingerprint, clean main checkout / dirty worktree (median of 5) | 49 ms / 46 ms |
| `cargo locate-project` | 22 ms |
| Entry: nextest run / sweep with 0, 5, 300 missed | 427 / 602 / 1,200 / 29,926 bytes |

The overhead is well under the 1 s or 1%-of-a-sweep threshold, so there
is no setting for it.

**A projected year:** 365 days of 50 mutation sweeps and 200 other runs.
"Typical" draws 0–12 missed per sweep; "worst case" has 300 missed in
every sweep. Both synthetic loads reopen and reclose the same ~600 gaps,
so they're harsher than real use.

| | Typical | Worst case |
|---|---|---|
| Plain JSON equivalent | 47.0 MiB | 767.6 MiB |
| As written (members) | 28.6 MiB (1.6×) | 103.2 MiB (7.4×) |
| After recompression | **3.8 MiB (12.5×)** | **55.3 MiB (13.9×)** |
| Recompression per day | 7 ms | 21 ms |
| `panoptest metrics --json`, end to end | **0.20 s, 97 MB RSS** | **5.5 s, 1.4 GB RSS** |

- Compression clears the 5× bar, so it earns its dependency.
- **Typical** use is well under the 1 s threshold. **The worst case
  breaches it.**
- A sweep's write re-reads the history to find the ever-missed set: about
  0.12 s typical, about 1.6 s and over 1 GB worst case.
- **Decision (maintainer, 2026-11-03):** ship without a snapshot, and add
  a daily snapshot of the derived state (open gaps, ever-missed set,
  running tallies) in a follow-up **after the release**, so replay and the
  write path are bounded at any scale. Until then, the typical load is
  well within the threshold, and the worst case is slow but correct.

The measurements also found two defects, both fixed before review:
- The summary listed every closure event: 33,757 in the typical year, a
  21 MB `--json`. It now lists the 100 most recent, with every count
  exact.
- `fit` re-serialized once per dropped closure, which is quadratic. It's
  now a single pass.

## Known limits

- A renamed file or function leaves its old gaps never closed.
- A metrics warning for an MCP-started run is only visible in the runner's
  stderr, which MCP discards.
- Atomic appends hold on local filesystems, not NFS. Readers tolerate a
  torn member.
