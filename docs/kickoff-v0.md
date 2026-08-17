# panoptest v0 — kickoff & frozen design

> Written 2026-08-16 at repo bootstrap, while the founding research was hot.
> A fresh session should be able to build M2 and M3 from this file alone.
> Sections marked **FROZEN** are contract; changing one is a deliberate
> decision recorded in this file, not a refactor.

## Origin & problem statement

Agent-driven development runs tests constantly, and the agent consumes the
runner's raw output. Two failure modes motivated this tool:

1. **Context flooding.** Mutation sweeps and large suites print hundreds of
   lines per run, repeatedly, and almost all of it is evidence of nothing.
   The fix is not a different transport — bytes cost the same wherever they
   land — it is an **output contract**: a verdict plus only the violations,
   with full logs stored for explicit, bounded retrieval.
2. **Instrument lies.** Two real incidents (observed 2026-08 in a private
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

## FROZEN — registry: `panoptest.toml` (schema 1)

Lives at the consuming repo's root.

```toml
schema = 1

[suite.mutants-crate]
cmd = ["cargo", "mutants", "-p", "{package}", "--test-tool=nextest"]
params = ["package"]          # every {param} used in cmd must be declared
parser = "mutants"            # mutants | nextest | generic   (required)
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
  (`{"panoptest": {"command": "panoptest", "args": ["mcp"]}}`). Tag v0.1.0
  (repo still private).
- **After v0.1.0** (each its own go/no-go): first consumer adoption (below);
  public flip + crates.io publish (`publish = false` comes off only then —
  crates.io names are permanent; `panoptest` verified free on crates.io and
  npm 2026-08-16); post-v0: LLM summarizer (OFF by default,
  OpenAI-compatible endpoint via `PANOPTEST_SUMMARY_BASE_URL/_MODEL/_API_KEY`,
  deterministic pre-trim before any request, API key read from env at call
  time and never stored or logged), fuzz parsers.

## First consumer (what adoption needs from v0)

The first consuming repo is a large Rust workspace whose runner is nextest
with serial test groups, and whose mutation runs are scoped per milestone
(`-p <crate>`, `--file`, or `--in-diff <git diff>`), never workspace-wide.
Adoption shape: a `panoptest.toml` with `mutants-crate` / `mutants-diff` /
`mutants-files` suites (all `expect = "all-caught"`, all
`--test-tool=nextest`), a `.cargo/mutants.toml` (`test_tool = "nextest"`),
and a project `.mcp.json`. v0 must therefore support: param templating into
`-p`/`--file`/`--in-diff`, `CARGO_MUTANTS_OUTPUT` redirection, and feature
passthrough embedded in suite `cmd` (e.g. `--features desktop`). Consumer-
side caveats (platform-cfg'd code shows false survivors on the wrong host;
property tests with random seeds are flaky mutant-killers; doctest-only pins
show as survivors under nextest) live in the consumer's own docs, not here.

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

## Conventions

- Rust, edition 2024, MSRV 1.85 (raise deliberately, changelog it).
- `// SPDX-License-Identifier: MIT OR Apache-2.0` one-liner atop each `.rs`.
- Merge commits only (squash/rebase disabled repo-side); commit trailers:
  `Co-Authored-By` when applicable.
- Clean-room rule: this repo is MIT OR Apache-2.0 — never paste prose or code
  from AGPL repos into it.
