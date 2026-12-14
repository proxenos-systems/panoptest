# panoptest v0 — kickoff & frozen design

> Written 2026-08-16 at repo bootstrap, while the founding research was hot.
> A fresh session should be able to build M2 and M3 from this file alone.
> Sections marked **FROZEN** are contract; changing one is a deliberate
> decision recorded in this file, not a refactor.

## v0.6 packaging amendment — 2026-12-14

Not a contract change. It supersedes the clause of the "After v0.1.0"
milestone below that says `publish = false` comes off only at the public
flip:

- **`publish = true` lands ahead of the public-flip go/no-go**, so that CI
  can dry-run the package (`cargo publish --dry-run`). The flag publishes
  nothing by itself; the crates.io publish is still that go/no-go.

## v0.6 contract amendments — 2026-10-28

Records stay `schema = 1`; the addition is additive. It supersedes
conflicting text below:

- **A new `Reason` string, `tool_missing`** (additive to the contract
  vocabulary). cargo exits 101 when it cannot find a subcommand, which is
  also nextest's `BUILD_FAILED` code, so a missing cargo-nextest read
  `build_failed` and a missing cargo-mutants read `unparseable_output`. At
  exit 101 both parsers now look first for cargo's own
  ``error: no such command: `<name>` `` line and report
  `InstrumentError(tool_missing)`; the text output says the suite's cargo
  subcommand is not installed. Nothing was tested and the suite's build was
  never attempted. The fixtures capture cargo's message with and without
  ANSI colour (`tests/fixtures/cargo/`).

## v0.5 contract amendments — 2026-10-04

A field run — agents driving panoptest over MCP against a few dozen
third-party repositories — filed nine findings (`docs/design/findings/`),
each fixed under a ruled option. Those that touch a frozen clause or a contract
vocabulary are recorded here. Records stay `schema = 1`; every addition is
additive and older records read unchanged. These supersede conflicting
text below:

- **nextest counts say when they are partial.** A run nextest cancelled
  (its fail-fast default stops scheduling after the first failure) prints
  `M/N tests run:`, and the summary parser now reads that form: M is `run`,
  and `TestCounts` gains an optional `not_run` = N − M. On the junit path,
  where the report silently omits cancelled tests, `not_run` comes from the
  same summary on stderr, or from the `warning: K/N tests were not run`
  line. It is present only when the runner reported a cancellation. The
  verdict is unchanged (a failure was observed either way, and fail-fast is
  the consumer's choice); what changes is that a partial count can no
  longer pass for a census, and that a cancelled failure behind a wrapper
  panoptest does not recognise (`cargo +stable nextest run`) reads
  `violated` instead of `unparseable_output`.
- **Two new `Reason` strings, `build_failed` and `list_failed`** (additive
  to the contract vocabulary). The nextest parser now reads nextest's exit
  code before any artifact, as the mutants parser does: exit 101 (the
  build failed) is `build_failed`, exit 104 (a test binary failed while
  listing its tests) is `list_failed`. Both are `InstrumentError` — nothing
  was tested — but they name the suite's build rather than panoptest's
  parser. `unparseable_output` is kept for genuine parse failures. The
  values are nextest's documented `BUILD_FAILED` /
  `TEST_LIST_CREATION_FAILED` codes, reproduced against 0.9.137.
- **A `mutant_timeout` record keeps the evidence it gathered.** Cargo-mutants
  exit 3 with timed-out mutants stays `InstrumentError(mutant_timeout)`, as
  the v0.2 amendment froze it: a timed-out mutant has no verdict, so no
  all-caught claim can be made. But the counts on such a record are
  complete, and the record now carries the names too: the missed mutants
  verbatim (byte-identical to a violated run's entries), then the
  timed-out mutants from `timeout.txt`, each prefixed `timeout: `. They
  land in `violations.jsonl` like any violation list, so `get_violations`
  pages them. This is the first `InstrumentError` that carries
  violations; every other reason still carries none. The compact renderer
  labels each line (`missed:` / `timeout:`) and, for this reason only,
  says the reading is incomplete rather than that it measured nothing.
- **`run_status`'s `binding` gains a third outcome, `call_bound`**, amending
  the v0.4.1 clause that made it a tagged outcome. When the record being
  read was bound by its call's own `root` (`root_source: "call"`) and this
  server resolves no binding of its own, the reply is
  `{"outcome": "call_bound"}` — no `detail`, no advice. `unresolved` was
  designed for a session that *moved* somewhere unresolvable; a server
  launched outside any registry, serving runs that each named their tree,
  is the setup the README recommends, and reporting the server's
  discovery error beside every such run read as an error for a problem the
  caller did not have (its `panoptest init` advice would create a stray
  registry that then disagrees with every call-bound record). `bound` and
  `unresolved` are unchanged, and a call-bound run read from a server that
  *does* resolve a binding still reports `bound` with `matches_record`.
- **`get_output` pages; the 8 KiB cap stays.** The M3 signature gains an
  optional `offset` (a byte position in the stream; default 0) and the
  reply gains `next_offset`: where a forward read stopped short of the end
  (the byte cap or `head`), `null` once it reached the end. Without
  `grep`, pages concatenate to exactly the stream (a line cut by the cap
  resumes mid-line; offsets count source bytes, also through invalid
  UTF-8); with `grep`, pages hold whole matching lines, and a single
  matching line longer than the cap is cut and its rest skipped. `offset`
  with `tail` is refused. The per-call caps (default 4096, hard 8192) are
  unchanged: the cap protects the caller's context, and paging means it no
  longer also decides which part of the evidence is reachable.
- **`run_status` points past its preview.** Beside `state`, `record` and
  `binding`, the reply carries `more_violations: {shown, total, tool:
  "get_violations"}` when the record's inlined preview (at most five items
  / 2 KiB) is shorter than `violations_total`; absent otherwise. `record`
  is untouched and stays byte-identical to the CLI's `--json`.
- **A `spawn_failed` run names the `PATH` it searched**, in the error and
  in the run's own `stderr.log` (under MCP the CLI's stderr is drained, so
  the store is the only place a caller can read it). The run-store rule
  that env *values* never land in the store governs `meta.json`'s
  structured fields and is unchanged there; `stderr.log` already holds
  whatever the tool prints, and this one line is written only when the
  program could not be started at all — `PATH` is the lookup that failed.
  A program spelled with a directory is not looked up, and the message
  says nothing about `PATH`. Recording the resolved `argv[0]` path in
  `meta.json` was considered and not done: matching the OS's own lookup
  (Windows `PATHEXT`, the executable bit) would be a reimplementation whose
  answer could differ from the spawn it claims to describe.
- **Run liveness is a heartbeat, not an age** (amends "FROZEN — run store":
  the one-hour rule for unfinished runs). The process that supervises a run
  — the CLI that spawned the tool and will write the verdict, and for a gate
  the CLI running it — rewrites `<run_dir>/heartbeat` every 30 s for the
  run's whole life, the first beat landing before the run's first record. A
  reader that did not spawn the run (`runs`, `show`, a second MCP server, a
  restarted one) reads an unfinished record as `running` while the
  heartbeat's mtime is at most 120 s old (`HEARTBEAT_STALE_SECS`, four
  intervals: room for a host saturated by the sweep it supervises, for a
  shared mount's attribute cache, and for coarse mtimes) and as
  `interrupted` once it is older. Age no longer matters either way: a run
  killed ten minutes in reads interrupted two minutes later, and an
  eight-hour mutation sweep that is still beating reads running. Liveness is
  the file's mtime and never a pid, so it holds when the store is read from
  another host or PID namespace over a shared mount. The mtime is judged by
  the clock that stamped it, not the reader's: on a shared mount every mtime
  is stamped by the filesystem's clock (measured: a VM guest whose clock was
  set 300 s behind its host; the shared filesystem stamped every mtime with
  the host's clock), and a reader ahead of that clock by more than 120 s
  would read a live run as interrupted and could prune it. So each judging
  call (`runs`, `show`, `run_status` on a run the server did not start,
  `prune`) rewrites one probe file at the store root,
  `.panoptest/clock-probe`, and takes "now" from its mtime. Where the probe
  cannot be written (a read-only store) the reader falls back to its wall
  clock, and `prune` then never deletes a run on its heartbeat. The legacy
  age rule compares the wall-clock `started` stamp and so stays on the wall
  clock; the fallback for a run whose `meta.json` is unreadable compares the
  directory's mtime and uses the probe. `prune` uses the same test, so a run
  with a fresh heartbeat is never pruned, however old. And `prune` deletes a
  run on its heartbeat only on a second look: the first prune that finds the
  heartbeat stale records a candidacy (`<run_dir>/prune-candidate`: the
  heartbeat mtime and the probe time it was seen at), and a later prune
  deletes only if the heartbeat mtime is still exactly the recorded one at
  least 120 s of probe time later. Any beat in between re-arms the
  candidacy, and a fresh heartbeat withdraws it. A live supervisor beats
  every 30 s, so it cannot leave its heartbeat untouched for that long:
  whatever stamps the mtimes and however skewed any clock is, the guard
  never deletes a live run. Finished runs and heartbeat-less records keep
  their one-look rules. A record with **no** heartbeat file — written before
  0.5 — keeps the one-hour rule unchanged. The heartbeat is an additive
  run-store file, like `tool.pid`.
- **An opt-in per-run artifact budget, off by default.** The registry gains
  a suite key `artifact_budget` and a `[limits] artifact_budget` default
  (`<positive integer><K|M|G>`, binary multiples; zero and bare numbers
  refused; a suite's own value wins; absent everywhere means no cap — there
  is no default value). While a run executes, the runner measures its run
  directory once a second (`BUDGET_SAMPLE_INTERVAL`; files only, symlinks
  not followed); past the budget it kills the tool's process group exactly
  as the wall-clock cap does, and the run is
  `InstrumentError(artifact_budget_exceeded)` — a new, additive `Reason`.
  Like a timeout, nothing is parsed from a killed run's half-written
  artifacts. The overshoot is whatever the tool writes in one sample
  interval. Retention is unchanged — it still counts runs, not bytes: a
  size-aware prune would need its own policy for which runs to sacrifice,
  and the budget already bounds what a retained run can hold.

## v0.4.1 contract amendments — 2026-08-18

v0.3 promised that reads follow the run rather than the binding. They did
not. Every read resolved a live registry *first* and failed on it, before the
run's own tree was ever consulted — so a session that moved into a worktree
with no registry of its own, the exact case v0.3's boundary was built to
catch, could not read back a run it had started seconds earlier in the tree it
left. v0.4 widened the same defect by letting a server launched outside any
registry start runs it then could not read. These supersede the v0.3 clauses
they name:

- **The registry is required only when the run's own tree is unknown.** A run
  this server started is read from the tree it measured, needing no live
  binding at all. A run this server never started is findable only through
  the live binding, so there a resolution failure is still fatal — there is
  no store to read, and guessing at one is worse than saying so. This is what
  the v0.3 clause "reads follow the run, not the binding" was always meant to
  say and now does. A read of a known run also no longer costs a `roots/list`
  round trip.
- **`run_status`'s `binding` becomes a tagged outcome**, amending the v0.3
  clause that introduced it. `outcome: "bound"` carries exactly the v0.3
  fields — `config_root`, `source`, `matches_record`, `roots` — so existing
  readers are unaffected; `outcome: "unresolved"` carries `detail`, the
  resolution error verbatim, which already names the tree and the fix. The
  tag reuses the `outcome` key from `binding.roots` rather than inventing a
  second vocabulary, and is not called `state` because the reply already
  spends that word on the run's own. A binding that could not be resolved and
  a binding that disagrees with the record are different answers, and a
  caller that cannot tell them apart cannot tell "you are somewhere else now"
  from "you are nowhere at all". Omitting the key instead would have been
  honest that there is no binding and silent about why — the degradation this
  facade exists to refuse.
- `record` is untouched and stays byte-identical to the CLI's `--json`
  (honesty test 10); records stay `schema = 1`.

## v0.4 contract amendments — 2026-08-18

v0.3 made a wrong worktree binding visible; it could not make it *fixable*
from the client, because the mechanism MCP defines for that — `roots` — is
unimplemented by Claude Code, by decision. Tool arguments carry the same
information over a channel no client can fail to support. These supersede
conflicting text below, including in the v0.3 section:

- **`start_run` and `start_gate` take an optional `root`, and it binds.**
  The value resolves through the same `discover_root` walk-up under the same
  worktree boundary, so a stale or hallucinated path is a named error rather
  than a silent bind. Two spellings are refused before the walk: a relative
  path (it could only resolve against the server's own stale directory,
  which is exactly what the parameter exists to bypass) and a path that is
  not an existing directory (it sits in no worktree, so there is no boundary
  to bound the walk, and a name that does not exist must not be able to
  reach a registry by climbing).
- **Resolution order is: launch `--root`, else the call's `root`, else the
  client's declared roots, else the walk-up.** A launch pin and a call
  `root` that resolve *different* registries is an error naming both trees —
  two deliberate bindings that contradict each other are never reconciled
  silently, in either direction. They are compared by resolved registry
  (`provenance::resolve` on both sides), never as spelled, so a subdirectory
  of the pin or a detour through `..` agrees with it. On agreement the pin is
  what bound and the record says `flag`, not `call`: the binding would be the
  same one either way.
- **`root_source` becomes `cwd | flag | client_root | call`**, and the roots
  report gains the outcome `call` (a call that names its own root does not
  ask the client). Records stay `schema = 1` — the addition is additive — and
  `run_status`'s `record` stays byte-identical to the CLI's `--json` (honesty
  test 10).
- **`expected_branch` is an assertion, checked after binding.** A mismatch
  refuses the call naming the expected branch, the actual one, and the
  resolved root. A detached HEAD is refused naming the detachment; a tree
  with no git provenance is refused as unverifiable, because an assertion
  that passes vacuously has answered a question nobody could check. (A
  record stating absent provenance is honest; an assertion doing so is not.)
  `expected_root` is subsumed — asserting a root you could bind to is the
  weaker use of the same value — and `expected_head` was considered and
  declined: callers rarely know their sha, and the detached-HEAD refusal
  already names it.
- **Both failures refuse at the call boundary: a tool error, never an
  `InstrumentError` record.** An `InstrumentError` is a *record*, and a run
  refused before it started measured nothing and has no store it could
  honestly appear in — neither the tree the caller meant nor the tree the
  server found may receive evidence about a run that never touched it. The
  reason strings `root_mismatch` and `branch_mismatch` appear verbatim in the
  messages and are contract, exactly as `Reason` strings are in records.
- **Every MCP request refuses unknown arguments.** A misspelled
  `expected_branch` would otherwise silently disable the assertion it was
  meant to make — the caller believing a guard is armed that never was — and
  a `root` offered to a read would be dropped rather than answered. Refusals
  the SDK raises before the handler (an unknown argument) arrive as an
  `isError` result rather than a JSON-RPC error; both are refusals that
  started nothing.
- **The tool description carries the instruction to pass the caller's
  working directory.** That is the delivery mechanism, not documentation: it
  rides the schema every client fetches, so it reaches precisely the callers
  `roots` could not.
- Per-call binding of *reads* remains a non-goal, as does reviving `roots`:
  the roots path is kept beside the per-call one and still serves conforming
  clients. (v0.4 shipped with a read still *requiring* a live binding it did
  not use, which made a server launched outside any registry able to start
  runs it could not read back. That was a defect, not a consequence, and
  v0.4.1 above fixes it.)

## v0.3 contract amendments — 2026-08-17

Worktrees broke the binding rule. A session that moves into a git worktree
mid-flight leaves the MCP server holding the directory it was launched in
forever, so it kept serving the original checkout — and a verdict about the
wrong tree is byte-identical to a verdict about the right one. The following
supersede conflicting text below:

- **Registry resolution is no longer "the working directory".** The order is
  now: `--root` if given, else the MCP client's declared roots, else the
  upward search from the working directory. The facade asks per call and
  never caches the answer: a client broadcasts
  `notifications/roots/list_changed` when its *added directories* change but
  not when the session merely changes directory, so a cache keyed on that
  notification would go stale precisely when it matters. Pulling per call
  needs no notification handler at all. All `roots` handling is confined to
  one function — SEP-2577 deprecates the mechanism with no successor in the
  SDK.
- **Roots does not work on Claude Code, and the original goal is therefore
  not met.** Measured against 2.1.234: it advertises no `roots` capability
  and never answers `roots/list`
  ([anthropics/claude-code#3315](https://github.com/anthropics/claude-code/issues/3315),
  closed as *not planned*; earlier versions advertised the capability and
  then hung). Every call there falls back to the working directory, so a
  session that moves into a worktree mid-flight still binds to the checkout
  the server was launched in. The roots path is kept because it is correct
  and conforming clients do answer, but on Claude Code the durable value of
  this release is the *reporting*, not the rebinding: `run_status` states
  the binding, `RootsReport` names why the client was not followed, and
  every record carries the tree it measured. A client that advertises roots
  and then does not serve them costs one stall per session, not one per
  call — the refusal is remembered, since a capability cannot change within
  a connection.
- **`discover_root` no longer leaves the git worktree it starts in.**
  Worktrees commonly live inside the checkout they branch from, so the old
  unbounded walk climbed out and bound to the parent's registry. A
  `panoptest.toml` found only above the boundary is now
  `ConfigError::OutsideWorktree`, naming both paths and the fix. Outside a
  repository, or with git unavailable, there is no boundary and the walk is
  unbounded as before. `--root` bypasses it: a spelled path is a deliberate
  choice.
- **Run records remain `schema = 1`** and gain an optional `context`:
  `config_root`, `root_source` (`cwd` | `flag` | `client_root`), and a
  best-effort `git` block (`head`, `branch`, `dirty`, `worktree_root`,
  `common_dir`). `worktree_root` + `common_dir` name a checkout exactly —
  two worktrees of one repository share the latter and differ in the former.
  `dirty` is recorded because panoptest measures the working tree, not the
  commit; the run store is excluded from that computation so the instrument
  does not read its own artifacts as tree changes. Absent git yields no
  block rather than a failed run. Pre-0.3 records deserialize with
  `context: None` and are not migrated.
- **`run_status` grows a `binding` key beside `state` and `record`** —
  never inside `record`, which stays byte-identical to the CLI's `--json`
  (honesty test 10). It carries the root the server is bound to right now,
  how it was chosen, and `matches_record`: whether the run being read
  measured that same tree. `start_run`/`start_gate` return the same
  `context` the record will carry, so a wrong binding is visible at bind
  time rather than after a verdict arrives.
- **Reads follow the run, not the binding.** The facade remembers the root
  each run it started measured, so `run_status`/`get_output`/
  `get_violations`/`cancel_run` keep working after the session moves. An
  unknown run names the tree that was searched.
- The CLI gains a global `--root <DIR>`, and a hidden `--root-source`
  carrying how the facade chose it so the record can say so.

## v0.2 contract amendments — 2026-08-16

The original frozen contracts were only hours old when the first integrity
review found gaps. The following deliberate amendments supersede conflicting
v0/v0.1 text below:

- Config remains `schema = 1` but adds named
  `[gate.<name>] suites = [...]` entries. Gate parameters are the stable
  first-use union of member-suite parameters. `panoptest check <gate>` runs
  members sequentially and fails fast; mutation suites participate exactly
  like test suites.
- Run records remain `schema = 1` but are redefined around a tagged
  `target` (`suite` or `gate`), optional parent ids, and gate-member state.
  No migration or legacy record support is provided. Run ids become
  `YYYYMMDD-HHMMSSZ-<pid>-<sequence>`, are atomically reserved, and are
  validated before every store path join. `meta.json` replacement is atomic.
- Complete violations live in immutable `violations.jsonl`. `meta.json`
  carries at most five items and 2 KiB for bounded status polling. Explicit
  CLI `run/show --json` hydrates the full list. MCP `get_violations` pages
  10 items/4 KiB by default with hard caps of 50 items/8 KiB.
- Recognized `cargo nextest run` invocations receive a per-run **tool**
  config carrying the store directory, derived profile, and JUnit path. The
  original profile remains the inheritance source. The consumer's own
  `.config/nextest.toml` is never touched or re-fed: nextest resolves it
  itself, at its own top priority, and panoptest's config ranks below it.
  (v0.2.0 had these slots inverted, which both demoted the repository config
  and made it illegal — nextest requires tool-defined test groups to be
  namespaced `@tool:<name>:…`. Fixed in v0.2.1.) Unknown wrappers use
  configured JUnit only with the staleness guard and otherwise parse the
  summary. Parsed counts must agree with nextest exit 0 (tests passed),
  4 (no tests), or 100 (tests failed).
- Cargo-mutants exit 3 with timeout-classified mutants is
  `InstrumentError(mutant_timeout)`. A timed-out mutant is incomplete
  evidence, not an all-caught success.
- JSON is state-aware in every state. Running records are complete but
  verdict-less; interrupted records receive a synthetic
  `InstrumentError(interrupted)` verdict. Output retrieval is incremental.
- MCP grows from five to eight tools by adding `list_gates`, `start_gate`,
  and `get_violations`. Existing suite tools remain.
- Linux CI runs the self-hosted `integrity` gate, including the focused
  `self-mutants --param file=src/verdict.rs` sweep.

## Origin & problem statement

Agent-driven development runs tests constantly, and the agent consumes the
runner's raw output. Two failure modes motivated this tool:

1. **Context flooding.** Mutation sweeps and large suites print hundreds of
   lines per run, repeatedly, and almost all of it is evidence of nothing.
   The fix is not a different transport — bytes cost the same wherever they
   land — it is an **output contract**: a verdict plus only the violations,
   with full logs stored for explicit, bounded retrieval.
2. **Instrument lies.** Two real incidents (observed 2026-08 in another
   Rust workspace, retold here from scratch): (a) a scripted source-splice
   harness whose text anchor had drifted applied as a no-op, so a
   discriminating test read as non-discriminating; (b) a nextest exact-match
   filter (`test(=name)`) matched **zero** tests against fully-qualified
   names — and nextest exits non-zero on "0 tests run", byte-for-byte what a
   real failure looks like to a script checking `returncode != 0`. The
   harness reported *17/17 mutations caught* while exercising nothing, twice,
   before an outside review caught it. Shared shape: **a red/green signal
   trusted before the instrument was shown able to produce both colours.**

panoptest therefore treats a test run as an **instrument reading**: every run
resolves to a three-valued verdict backed by structural evidence, and "the
instrument did not actually measure anything" is a first-class outcome that
can never masquerade as success — or as failure.

## FROZEN — verdicts and exit codes

Verdict: `Met | Violated | InstrumentError(reason)`.

| CLI exit | Verdict |
|---|---|
| 0 | Met |
| 1 | usage error (bad args, unknown suite, undeclared param, unimplemented) |
| 2 | Violated |
| 4 | InstrumentError |

Every verdict carries structural evidence: counts (tests selected/run/failed;
mutants generated/caught/missed/unviable/timeout), wall-clock duration, and
the underlying tool's exit code. Evidence has a tier: `strong` (parsed
structural counts) or `weak` (generic parser — exit code only, no proof of
selection). Weak evidence is printed as such, always.

Expectation semantics:

- `expect = "pass"`: parser reports success AND ≥ 1 test executed → Met.
  Parser reports failure with ≥ 1 executed → Violated.
  0 executed → InstrumentError(`zero_selected`). Tool crash, unparseable
  output, wall-clock timeout → InstrumentError.
- `expect = "fail"` (the splice/discriminate contract): ≥ 1 executed AND
  ≥ 1 failed → Met. ≥ 1 executed AND 0 failed → Violated.
  0 executed → InstrumentError(`zero_selected`) — this is incident (b) made
  structurally impossible.
- `expect = "all-caught"` (parser = `mutants` only): ≥ 1 mutant generated AND
  `missed == 0` → Met (timeout-killed mutants count as detected — a mutant
  that hangs the suite did not survive; the verdict line still reports the
  timeout count distinctly). `missed > 0` → Violated. Baseline red, invalid
  diff, or 0 mutants generated → InstrumentError (`baseline_failed` /
  `bad_diff` / `zero_mutants`). Unviable mutants are reported and never
  affect the verdict.

Decided: `expect = "fail"` is **refused at config-load** on
`parser = "generic"` — a generic parser cannot prove selection, so it cannot
honestly serve the discriminate contract. Revisit only with a real consumer
in hand.

Amended 2026-11-18, with a consumer in hand: `parser = "declared"` (a
script writes `{"run", "failed"}` to the file named in
`PANOPTEST_COUNTS_FILE`) proves selection, so `expect = "fail"` is accepted
with it. Its exit must agree with the counts (0 iff no failure; any exit
when no test ran); generic is unchanged. See the README, "A suite that
judges its own result".

## FROZEN — registry: `panoptest.toml` (schema 1)

Lives at the consuming repo's root.

```toml
schema = 1

[suite.mutants-crate]
cmd = ["cargo", "mutants", "-p", "{package}", "--test-tool=nextest"]
params = ["package"]          # every {param} used in cmd must be declared
parser = "mutants"            # mutants | nextest | generic | declared (required)
expect = "all-caught"         # pass | fail | all-caught      (default: pass)
timeout = "45m"               # optional wall-clock cap → InstrumentError(timeout)
env = { CARGO_TERM_COLOR = "never" }   # optional, merged over inherited env
cwd = "."                     # optional, repo-root-relative
description = "scoped mutation sweep of one crate"
```

- `cmd` is an **argv array — no shell, ever**. `{param}` templating
  substitutes only *within* a single argv element; `{{`/`}}` escape literal
  braces; an undeclared or missing param is a usage error. A param value with
  spaces stays one argv element. This is the entire injection surface: none.
- `panoptest init` scaffolds the file and appends `/.panoptest/` to
  `.gitignore`.

## FROZEN — run store

```
.panoptest/runs/<run-id>/
  meta.json     # suite, resolved argv, cwd, env-override NAMES (never values),
                # started/finished timestamps, tool exit code, verdict {kind,
                # reason, counts, evidence tier}
  stdout.log
  stderr.log
  artifacts/    # parser-owned; for mutants runs, CARGO_MUTANTS_OUTPUT points here
```

- meta.json records env-override **names only** — test environments can hold
  secrets; values never land in the store.
- Retention: at run start, prune to the newest `retention.runs` (default 20).
  Never prune a run without a `finished` stamp that is < 1 h old (it may be
  live). Older unfinished runs are `interrupted` and prunable.
- Run-id: sortable `YYYYMMDD-HHMMSSZ-<pid>` (UTC). No extra dependency for
  randomness; pid disambiguates concurrent starts within a second.

## FROZEN — CLI surface

```
panoptest init
panoptest list
panoptest run <suite> [--param k=v]... [--json]
panoptest runs
panoptest show <run-id> [--json]
panoptest output <run-id> [--stream stdout|stderr|artifact --path <rel>]
                 [--grep RE] [--head N | --tail N] [--max-bytes B]
panoptest mcp
```

Compact stdout contract for `run` (and `show`): one verdict line, one counts
line, a bounded violation list (e.g. missed mutants, ≤ 20 then `+N more`),
and a pointer line (`run <id>; full output: .panoptest/runs/<id>/`). A green
run is ~6 lines. `--json` emits the full verdict object (same shape the MCP
facade returns — single source of truth).

## FROZEN — MCP facade (M3)

`panoptest mcp` serves stdio MCP. Tools:

- `list_suites()` → `[{name, parser, expect, params, description}]`
- `start_run({suite, params?})` → `{run_id}` — returns immediately.
  **Implementation rule: `start_run` spawns the panoptest CLI itself**
  (`panoptest run <suite> --json` against the store), so CLI and MCP share
  one execution path and the runner owns its own meta writes; the server is
  a thin supervisor holding a child table.
- `run_status({run_id})` → `{state: running|finished|interrupted, verdict?,
  counts?, duration?}` — a run found without a finish stamp and without a
  live child is reported `interrupted` (an InstrumentError at read time);
  the server never fabricates a verdict it did not observe.
- `get_output({run_id, stream, path?, grep?, head?, tail?, max_bytes})` —
  bounded excerpt + a truncation marker + the stream's total size.
  **Hard cap 8192 bytes per call, default 4096**, truncated on a char
  boundary.
- `cancel_run({run_id})` — kills the child's process group (Unix); Windows is
  best-effort (`taskkill /T` semantics) and documented as such.

Core stays synchronous; async (tokio) enters only inside the `mcp` module
with the rmcp SDK. Pin rmcp to an exact version at M3 start (it is pre-1.0).

## Parsers

- **`mutants`** (cargo-mutants): set `CARGO_MUTANTS_OUTPUT` into the run's
  `artifacts/`; read `outcomes.json` plus `missed.txt` / `caught.txt` /
  `unviable.txt` / `timeout.txt`. Map tool exit codes (fact pack below).
  Parse minimally (counts + lists) to survive schema drift; document a
  minimum cargo-mutants version.
- **`nextest`**: junit-first — if the consuming repo's nextest profile writes
  junit XML (`[profile.<p>.junit] path`), read it; else parse the final
  human summary line, shaped like:
  `Summary [  12.345s] 128 tests run: 128 passed, 0 failed, 5 skipped`.
  Both paths fixture-pinned. Either path yields the selected-count that
  powers `zero_selected` honesty.
- **`generic`**: exit code + bounded output tail; evidence tier `weak`.
- **`declared`** (added 2026-11-18): reads `{"run", "failed"}` from the
  file panoptest names in `PANOPTEST_COUNTS_FILE`; evidence tier `strong`;
  exit must agree with the counts (0 iff no failure; any exit when no test
  ran). README, "A suite that judges its own result".

## Honesty tests (must exist; most are M2)

1. Zero-selected (a filter matching nothing) ⇒ InstrumentError, never Met —
   the founding regression.
2. `expect = "fail"` against a passing suite ⇒ Violated (not InstrumentError).
3. mutants baseline-red (tool exit 4) ⇒ InstrumentError(`baseline_failed`).
4. mutants zero-generated ⇒ InstrumentError(`zero_mutants`).
5. Both-colours end-to-end on a committed fixture crate: `all-caught` ⇒ Met;
   with the killing test weakened ⇒ Violated. The instrument demonstrates it
   can produce both colours — the repo's founding principle applied to
   itself.
6. Generic-parser verdicts carry `evidence: weak`; `expect = "fail"` on
   generic is refused at config load.
7. `get_output` never exceeds `max_bytes`, even mid-UTF-8.
8. Prune never deletes the run being written.
9. Templating: undeclared param ⇒ usage error; `{{` escapes; spaces don't
   split argv.
10. (M3) CLI `--json` and MCP return byte-identical verdict objects for the
    same run.

## Milestones

- **M2 — core engine** (sync, no tokio): registry loader, runner, run store,
  expectation engine, three parsers with committed fixtures (including a real
  captured `mutants.out`), full CLI, honesty tests 1–9, self-hosting: this
  repo's own `panoptest.toml` registers its test suite and CI invokes the
  built binary on it.
  Dep shortlist: clap (derive), serde + serde_json, toml, thiserror
  (+ anyhow in the bin), regex, time (RFC 3339, `Z` suffix), and a junit
  reader chosen at implementation (quick-xml vs roxmltree). Nothing else
  without a stated reason.
- **M3 — MCP facade**: rmcp pinned exact, the five tools above, honesty test
  10, a documented Claude Code smoke test via a local `.mcp.json`
  (`{"panoptest": {"command": "panoptest", "args": ["mcp"]}}`). Tag v0.1.0.
- **After v0.1.0** (each its own go/no-go): first consumer adoption;
  public flip + crates.io publish (`publish = false` comes off only then —
  crates.io names are permanent; `panoptest` verified free on crates.io and
  npm 2026-08-16); post-v0: LLM summarizer (OFF by default,
  OpenAI-compatible endpoint via `PANOPTEST_SUMMARY_BASE_URL/_MODEL/_API_KEY`,
  deterministic pre-trim before any request, API key read from env at call
  time and never stored or logged), fuzz parsers.

## First consumer (what adoption needs from v0)

> *Edited 2026-10-28, before the public release:* this section described
> the first consuming repository, which is not public, and that
> description was removed. What it required of v0 stays: `{param}`
> templating into `-p` / `--file` / `--in-diff`, `CARGO_MUTANTS_OUTPUT`
> redirection, and feature flags passed inside a suite's `cmd`. All three
> shipped in v0.1.0.

Consumer-side caveats (platform-cfg'd code shows false survivors on the
wrong host; property tests with random seeds are flaky mutant-killers;
doctest-only pins show as survivors under nextest) live in the consumer's
own docs, not here.

## Fact pack — cargo-mutants (verified 2026-08-16, mutants.rs + nexte.st)

- Builds in a **copied scratch tree** under `$TMPDIR` (reflink/CoW on APFS),
  auto-deleted after the run; the live tree is never touched (unless
  `--in-place`, which we never use). One scratch tree per `--jobs` job;
  a Rust target dir commonly ≥ 2 GB per job.
- Exit codes: 0 all-caught · 1 usage · 2 missed mutants · 3 timeouts ·
  4 **baseline failed** · 5 in-diff doesn't match tree · 6 invalid diff ·
  70 internal error.
- Config `.cargo/mutants.toml`: `test_tool = "nextest"`,
  `timeout_multiplier`, `minimum_test_timeout`, `exclude_globs`,
  `examine_globs`, `exclude_re`/`examine_re`, `error_values`,
  `additional_cargo_args`, `additional_cargo_test_args`, `features`,
  `all_features`, `no_default_features`, `output`, `profile`.
- Scoping flags: `-p/--package`, `-f/--file GLOB`, `-e/--exclude GLOB`,
  `--examine-re`/`--exclude-re`, `--in-diff FILE` (applies **after** the
  other filters; expects `b/`-prefixed or bare new-side filenames).
- Artifacts in the output dir (default `mutants.out/` in the tree root;
  relocatable via `--output` or `CARGO_MUTANTS_OUTPUT`): `mutants.json`,
  `outcomes.json`, `caught.txt`, `missed.txt`, `unviable.txt`,
  `timeout.txt`, per-mutant `logs/`.
- nextest integration: `--test-tool=nextest` or config `test_tool`;
  **nextest does not run doctests**, so doctest-only-pinned behaviour shows
  as a survivor — a consumer-side triage policy, not a panoptest concern.
- Feature flags pass through: `--features`, `--all-features`,
  `--no-default-features` (CLI takes precedence; features combine).
- Zero mutants found is **not** a distinct tool exit — panoptest must detect
  it from the counts and raise InstrumentError(`zero_mutants`) itself.

## M2 implementation decisions (as-built, 2026-08-16)

Recorded per the change-control note at the top; nothing here alters a
FROZEN section — these are the choices the kickoff left open, as shipped:

- **Exit-constant names** are documentation-exact (`EXPECTATION_MET`,
  `USAGE_ERROR`, `EXPECTATION_VIOLATED`, `INSTRUMENT_ERROR`; values frozen,
  unchanged). A Greek surface vocabulary (telos/hamartia/parabasis/aporia)
  was considered and declined, user-decided: obviousness to agents is the
  product; the words survive as rustdoc flavor. clap parse errors map
  help/version → 0, everything else → 1 (clap's own exit 2 never escapes;
  pinned by binary-level tests).
- **junit reader = roxmltree** (read-only DOM for KB-sized files, licence
  twin, MSRV far under ours). Junit-first is guarded by a pre-spawn
  `(mtime, len)` snapshot: an UNCHANGED signature means this run never
  wrote the file — fall back to the summary line. Capture-pinned nextest
  facts: Summary is on stderr, the failed clause is omitted when zero,
  zero-selected still writes both a Summary line and a `tests="0"` junit,
  and output can arrive ANSI-colored (the parser strips escapes).
- **mutants counts come from the four `*.txt` files**, not `outcomes.json`
  (deviation from the sketch above, capture-pinned: the zero-mutants run
  does not write `outcomes.json` at all). Meaningless-count exits
  (4 / 5 / 6 / 1 / 70) are decided from the exit code before artifacts are
  touched.
- **Count/exit disagreement is an instrument error**: 0-failed with a
  non-zero exit, mutants exit 2 with `missed == 0` (and friends) resolve to
  `tool_error`, never by trusting one side.
- **`parser = "mutants"` serves only `expect = "all-caught"`** in schema 1
  (refused at load, both directions); declared-but-unused params are
  refused too.
- **CLI `output` is unbounded by default** (`--max-bytes` opts in; the MCP
  facade will impose the 4096/8192 caps); the truncation marker prints to
  stderr so stdout stays clean excerpt data. Artifact retrieval refuses
  absolute paths and any non-plain component.
- **`show` semantics**: a finished run re-exits with its verdict's code; a
  still-running run is a usage error ("no verdict yet"); an interrupted run
  exits 4.
- **Timeout kill is direct-child-only in M2** (documented in the runner;
  process-group / `taskkill /T` semantics arrive with M3 `cancel_run`).
- **Self-host e2e split is a nextest filterset** (`e2e_` name prefix), not
  an env skip; the only tool-missing escape is the loud, printing
  `PANOPTEST_ALLOW_MISSING_TOOLS=1`. CI pins cargo-nextest 0.9.137 +
  cargo-mutants 27.1.0 (= the fixture capture versions).
- **Retention is configurable** via `[retention] runs = N` (default 20,
  zero refused).

## M3 implementation decisions (as-built, 2026-08-16)

Recorded per the change-control note at the top. Two frozen clauses are
reconciled here (marked **deviation**); everything else fills choices the
kickoff left open.

- **rmcp is post-1.0**: the SDK is at 3.1.2, not pre-1.0 as sketched. The
  pin discipline stands — `rmcp = "=3.1.2"`, a bump is a deliberate commit.
  Its floor forced **MSRV 1.85 → 1.88** (changelog'd). schemars (1.x, the
  rmcp major) and tokio (mcp module only; no `macros` — the entry stays a
  sync fn over a hand-built runtime) came with it, plus `libc` on Unix for
  the group kills. `mcp` exits 0 on a clean client disconnect, 1 on
  transport/runtime errors.
- **The id handoff is `run --print-run-id`** (additive flag): the runner
  keeps minting ids; the CLI prints the id to stderr — stdout stays pure
  verdict JSON — and only after the STARTED record write, so every id a
  supervisor sees resolves to a readable meta.json and a usage error never
  releases one. `start_run` nulls the child's stdout, shape-validates the
  id line, then hands stderr to a drain task (pipe-full deadlock is
  structurally impossible). Rejected: server-minted ids (the frozen id
  format pid-collides under one server pid) and store-dir scans (racy).
- **`run_status` returns `{state, record?}`** — **deviation** from the
  sketched `{state, verdict?, counts?, duration?}`: the as-built Verdict
  already embeds counts and the canonical record embeds all three, so the
  sketch would have forced a second serialization path and duplicated
  counts. The structured `record` is the parsed canonical object; the text
  content carries the EXACT `render_json` bytes (byte-identical to
  `show --json` minus the trailing newline) — which upgrades honesty test
  10 to a whole-object byte comparison. A running run gets
  `{state, started}` and a one-line text: no verdict-less run is ever
  presented as one.
- **State truth**: supervised runs are exact via the child table, whose
  entries tombstone to `Done` and are never removed (removal would drop a
  dead run back onto the 3600s grace heuristic and report it running —
  the dishonesty the frozen clause forbids); `Done` + no finish stamp =
  `interrupted` immediately. Foreign runs read via `RunRecord::state`,
  the same heuristic `runs`/`show` use, so the CLI and the facade always
  agree on them.
- **`cancel_run` reaches only the server's own children** — **deviation
  by narrowing**: the frozen text's "the child's process group" is
  honored literally; a foreign or unknown run is refused rather than
  guessed at through a possibly recycled `tool.pid`. Unix kill ordering
  is load-bearing: CLI first (it can never observe its tool's death and
  write a finished record for a cancelled run), then the tool's group.
  Windows necessarily reverses: `taskkill /T` tree-walks live parent
  links, so it starts from the still-live CLI, tool-pid backstop second;
  best-effort as frozen.
- **The runner owns group semantics on every kill path** (closing the M2
  note): the tool is spawned `process_group(0)` (Unix), cap kills are
  `killpg`, and the pid lands best-effort in `<run_dir>/tool.pid` — an
  additive run-store file; the microseconds between spawn and the write
  are an accepted cancel blind spot. Leaving the foreground group breaks
  terminal Ctrl-C, so SIGINT/SIGTERM are forwarded: note-only handlers,
  the poll loop kills the group and re-raises under the default
  disposition — the CLI dies signal-fashion without writing a finished
  record. Windows cap kills upgrade to best-effort `taskkill /T`.
- **`get_output` clamps, never refuses, oversized asks**:
  `min(requested | 4096, 8192)`; `max_bytes: 0` is honored (empty text,
  truthful `total_bytes`). The CLI's clap-enforced selection rules are
  re-enforced at the MCP boundary; the read runs on the blocking pool.
  Both surfaces run on one `output::read_excerpt` seam (the traversal
  guard moved from the CLI into it).
- **The server never dies for want of a registry**: per-call
  `load_registry()` from the server's cwd (children inherit it — one
  root), errors name `panoptest init`, and the server keeps serving — a
  startup death reads as "failed to connect" in the client. Consequence
  of per-run pruning: a heavily used server can prune a finished run an
  agent still meant to query, and `run_status`/`get_output` then return
  unknown-run — retention working as frozen, named here so nobody
  re-litigates it.
- **The `.mcp.json` sketch is shorthand**: the real Claude Code schema
  nests under `mcpServers` (README shows the working file).

## Conventions

- Rust, edition 2024, MSRV 1.88 (raised from 1.85 at M3; see above). Raise
  it deliberately, and changelog it. `rust-version` in `Cargo.toml` is the
  source of truth.
- `// SPDX-License-Identifier: MIT OR Apache-2.0` one-liner atop each `.rs`.
- Merge commits only (squash/rebase disabled repo-side); commit trailers:
  `Co-Authored-By` when applicable.
- Clean-room rule: this repo is MIT OR Apache-2.0 — never paste prose or code
  from AGPL repos into it.
