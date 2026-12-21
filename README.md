# panoptest

[![CI](https://img.shields.io/github/actions/workflow/status/proxenos-systems/panoptest/ci.yml?branch=main&label=CI)](https://github.com/proxenos-systems/panoptest/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/panoptest)](https://crates.io/crates/panoptest)
[![docs.rs](https://img.shields.io/docsrs/panoptest)](https://docs.rs/panoptest)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
[![MSRV 1.88](https://img.shields.io/badge/MSRV-1.88-blue)](Cargo.toml)

> πανόπτης, "all-seeing" — evidence-grade test orchestration for agent-driven
> development.
>
> *Quis custodiet ipsos custodes?* Your tests watch your code; panoptest
> watches the tests.

**Status: v0.6.0, early.** The core engine and MCP facade are
self-hosting; the contract surfaces are frozen (see
[Stability](#stability)), the rest may still move. Named gates make
mutation testing part of the same required verification contract as
ordinary tests. The original design record lives in
[docs/design/kickoff-v0.md](docs/design/kickoff-v0.md); its dated amendment
sections (v0.2 through v0.6) supersede the early frozen sketches, and
[docs/design/](docs/design/README.md) holds the dated records behind them.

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
- **Named verification gates** — `panoptest check <gate>` runs a gate's
  suites in order and stops at the first violation or instrument error.
  Mutation suites are ordinary gate members, not a separate best-effort
  workflow.
- **Three-valued verdicts** — every run resolves to `met`, `violated` or
  `instrument_error`. A run that measured nothing, such as one that selected
  zero tests, is an instrument error, never a pass ([Verdicts](#verdicts)).
- **Bounded output** — a green run prints a handful of lines; full logs and
  artifacts land in a local run store, read back in bounded excerpts
  ([What a run stores](#what-a-run-stores)).
- **MCP-native** — `panoptest mcp` serves the same core over the Model
  Context Protocol. Long runs never block a turn
  ([MCP setup](#mcp-setup-claude-code)).
- **Metrics (experimental)** — off unless the registry or
  `PANOPTEST_METRICS=on` turns it on (the registry `panoptest init` writes
  does); it tallies what panoptest has caught
  ([Metrics](#metrics-experimental)).
- **Parsers** — cargo-nextest and cargo-mutants, a generic exit-code parser
  that marks its verdicts as weak evidence, and a declared parser for a
  script that writes its own test counts ([Parsers](#parsers)).

## Quickstart

**Prerequisites:** Rust 1.88 or newer, git, and the tools your suites
run. The parsers are tested against **cargo-nextest 0.9.137** and
**cargo-mutants 27.1.0** (`cargo install --locked cargo-nextest
cargo-mutants`). A suite whose cargo subcommand is not installed reads
`instrument_error` with reason `tool_missing`, not a failed build.

```console
cargo install --locked panoptest
cd your-rust-repo
panoptest init --mcp      # panoptest.toml, the .gitignore entry, and .mcp.json
```

(To build the same release from the repository instead:
`cargo install --locked --git https://github.com/proxenos-systems/panoptest --tag v0.6.0`.)

Uncomment the example suites in `panoptest.toml`, then:

```console
panoptest list                                   # what is registered
panoptest run tests                              # one suite, a compact verdict
panoptest check verify --param file=src/lib.rs   # a gate: tests, then mutants
panoptest output <run-id> --stream stderr --tail 40
```

The exit code is the verdict ([Exit codes](#exit-codes-frozen)); `--json`
prints the whole record. `output` reads one suite's run: after a `check`,
take the id from the gate's `member` lines, not the gate's own.

## Registry and gates

Each suite is a `[suite.name]` table; `[gate.name] suites = [...]` composes
suites in order.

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

### Verdicts

Every run resolves to `met`, `violated` or `instrument_error`, with
structural evidence attached (tests selected/run/failed; mutants
generated/caught/missed). "Zero tests selected" (`zero_selected`), "zero
mutants generated" (`zero_mutants`), and "baseline already failing"
(`baseline_failed`) are instrument errors — never a pass.
`expect = "fail"` is a first-class contract for splice/discriminate
workflows: the run must select ≥ 1 test **and** observe ≥ 1 failure.

### Parsers

`parser = "nextest"` and `parser = "mutants"` read cargo-nextest and
cargo-mutants; `parser = "generic"` sees only the exit code and honestly
marks its verdicts as weak evidence; `parser = "declared"` takes the test
counts a script writes itself (see
[A suite that judges its own result](#a-suite-that-judges-its-own-result)).

Recognized nextest commands receive a per-run JUnit/store configuration, so
concurrent runs cannot consume each other's reports. A suite that does not
build, or whose test binaries cannot be listed, reads `build_failed` or
`list_failed` (nextest exit 101 / 104), not `unparseable_output`, which is
kept for output panoptest genuinely could not read, and one whose cargo
subcommand (cargo-nextest, cargo-mutants) is not installed reads
`tool_missing` — cargo exits 101 for that too. Cargo-mutants exit 3 is an
instrument error (`mutant_timeout`), never an all-caught success; its
record still lists the missed mutants and, marked `timeout: `, the
timed-out ones, for `get_violations` to page. Under nextest's default
fail-fast profile the counts cover only the tests that ran; the record then
carries `not_run`, the selected tests nextest cancelled. Pass
`--no-fail-fast` (or configure the profile) when you want a census of the
suite.

### Bounding what a run writes

A run's logs and artifacts land in the run store inside your repository, and
nothing bounds them by default. Usually that is fine. It stops being fine
when a mutant turns a loop counter into an infinite loop (`i += 1` →
`i *= 1`) in code whose tests print: each such mutant's log grows until
cargo-mutants' per-mutant timeout kills it — one real sweep left 20 GB in
a single run directory, its largest log 5.4 GB — and a full disk then fails
whatever else shares it. An opt-in budget caps it:

```toml
[limits]
artifact_budget = "10G"       # default for every suite (K | M | G, binary)

[suite.mutants]
cmd = ["cargo", "mutants", "--file", "{file}", "--test-tool=nextest"]
params = ["file"]
parser = "mutants"
expect = "all-caught"
artifact_budget = "2G"        # a suite's own value wins
```

The runner measures the run directory once a second; past the budget it
kills the tool's process group and records `instrument_error` with reason
`artifact_budget_exceeded`. It is a cap on the run store, not on the tool's
scratch space elsewhere (cargo-mutants' build copies under `$TMPDIR` are not
counted), and retention still counts runs, not bytes.

### A suite that judges its own result

A script that runs tests its own way — a simulator, a device, a
splice-and-check harness — can use `parser = "generic"`, but then panoptest
sees only its exit code. The verdict has no counts, its evidence reads
`weak`, and nothing in the record shows that a test was selected and ran,
as opposed to the script running nothing and exiting non-zero. Citing such
a run means reading the script's own count line out of its `stdout.log`.

`parser = "declared"` lets the script hand its counts to the verdict
instead:

```toml
[suite.discriminate]
cmd = ["scripts/discriminate.sh", "{test}"]
params = ["test"]
parser = "declared"
expect = "fail"               # pass | fail  (default: pass)
```

Before the run starts, panoptest names a fresh file in the environment
variable `PANOPTEST_COUNTS_FILE` (`artifacts/counts.json` in the run's
directory, an absolute path). The script writes exactly two keys there and
exits the way a test runner does — 0 when no test failed, non-zero when one
did — leaving the judging to panoptest:

```sh
# ...run the tests, counting how many ran and how many failed...
printf '{"run": %d, "failed": %d}\n' "$run" "$failed" > "$PANOPTEST_COUNTS_FILE"
[ "$failed" -eq 0 ]
```

The counts are then judged like nextest's, with strong evidence:
`expect = "pass"` is met when tests ran and none failed, `expect = "fail"`
when tests ran and at least one failed, and a run of zero tests is
`instrument_error` (`zero_selected`) under either, whatever the exit code
(runners commonly exit non-zero when nothing is selected). The rest fails
closed, as `instrument_error`, never as evidence:

| What happened | Reason |
|---|---|
| no file, something other than a regular file (a directory, a named pipe, a symbolic link), or one that is not exactly `{"run": <n>, "failed": <n>}` with `failed <= run` (extra keys, a missing key, negative or non-integer numbers, more than 4 KiB) | `unparseable_output` |
| the exit disagrees with the counts: 0 with a failure, non-zero with tests run and none failed, or killed by a signal (on Unix; on Windows a crash's exit code cannot be told from the script's own) | `tool_error` |

So a script that hits a fault of its own — a missing simulator, a build that
did not finish — should exit without writing the file. The file stays in
the run's `artifacts/`, readable with `get_output` (`stream: "artifact"`,
`path: "counts.json"`). A declared run's violations list no test names, and
its counts always read `skipped: 0`: the file has no way to report skips,
so that zero is not a measurement.

panoptest sets `PANOPTEST_COUNTS_FILE` itself, over any value in the
suite's `env` table or the inherited environment. Only the file's own name
is checked for a link: a script that replaces `artifacts/` with a link is
not refused. The file must be UTF-8
(or plain ASCII) JSON; one leading byte-order mark is ignored. On Windows, PowerShell 5.1's `>` and `Out-File`
write UTF-16, which reads `unparseable_output`; use
`Set-Content -LiteralPath $env:PANOPTEST_COUNTS_FILE -Value ...` instead.

## Exit codes (frozen)

| Code | Meaning |
|---|---|
| 0 | expectation met |
| 1 | usage error |
| 2 | expectation violated |
| 4 | instrument error — no trustworthy verdict was produced |

## CLI

| Command | What |
|---|---|
| `panoptest init [--mcp]` | write `panoptest.toml` (refuses to overwrite), add `/.panoptest/` to `.gitignore`; `--mcp` also writes `.mcp.json` unless one exists, and works in an already-initialised repo |
| `panoptest list` | the registered suites and gates |
| `panoptest run <suite> [--param K=V]… [--json]` | run one suite and print its verdict |
| `panoptest check <gate> [--param K=V]… [--json]` | run a gate's suites in order, stopping at the first violation or instrument error |
| `panoptest runs` | recent runs, newest first |
| `panoptest show <run-id> [--json]` | a stored run's verdict |
| `panoptest output <run-id> [--stream stdout\|stderr\|artifact] [--path REL] [--grep RE] [--head N\|--tail N] [--max-bytes B]` | a bounded excerpt of what a run stored |
| `panoptest mcp` | serve the same core over MCP on stdio |
| `panoptest metrics [--since DATE] [--json]` | what panoptest has caught in this repository, across its worktrees (experimental; see [Metrics](#metrics-experimental)) |

Every command takes `--root DIR` to name the directory holding
`panoptest.toml` instead of searching upward from the working directory.
Old runs are pruned automatically when a new one starts.

**Platforms.** Linux and macOS are fully supported. Windows runs the same
suites (CI covers all three), but cancelling a run there is a best-effort
`taskkill /T /F` of the process tree, and Ctrl-C is not forwarded to the
tool.

## MCP setup (Claude Code)

Install the binary somewhere on `PATH` (see [Quickstart](#quickstart);
from a clone, `cargo install --locked --path .`). Then register it in a
`.mcp.json` at the consuming repo's root, beside its `panoptest.toml` —
`panoptest init --mcp` writes exactly this:

```json
{
  "mcpServers": {
    "panoptest": { "command": "panoptest", "args": ["mcp"] }
  }
}
```

Smoke test: start `claude` in that repo, approve the `panoptest` server
when prompted, and check `/mcp` shows the nine tools. Then, from the
session: `list_suites`/`list_gates` inspect the registry;
`start_run`/`start_gate` return a run id immediately, and `cancel_run`
cancels a run this server started; `run_status` polls the complete
state-aware record; `get_output` retrieves a bounded excerpt, and
`get_violations` pages the full violation list. MCP output/violation
retrieval honors its documented 8192-byte hard caps, and neither cap
limits what you can reach: a `get_output` read that stops short returns
`next_offset`, which you pass back as `offset` to read the next page, so a
stream of any size can be read whole. `run_status` inlines at most five
violations; when that preview is shorter than `violations_total`, the reply
carries `more_violations` naming `get_violations`. `get_metrics`
(experimental) answers whether panoptest has been catching anything here;
see [Metrics](#metrics-experimental).

### A suite's environment

A suite runs in the environment panoptest itself was started with, plus the
suite's own `env` table merged over it. Under MCP that is the environment
your client launched `panoptest mcp` with, as it was at launch — not the
agent's shell. Clients commonly hand a stdio server a filtered environment
(a few variables such as `PATH`, `HOME` and the locale), and anything the
agent adds to its own `PATH` later in the session never reaches the server.
When a suite cannot find `cargo` or a proxy setting is missing, fix it in
the client's MCP-server configuration (the `env` of the `panoptest` entry),
not by hard-coding one machine's `PATH` into the committed
`panoptest.toml`. A `spawn_failed` run says which `PATH` it searched, in
the error and in the run's `stderr.log`.

### What a run stores

Everything a run produced is under `.panoptest/runs/<run-id>/`, and the
artifacts are readable over MCP as `get_output` with `stream: "artifact"`
and a `path` relative to `artifacts/`:

| Path | What |
|---|---|
| `meta.json` | the record `run_status` returns (violations as a preview: at most five, and 2 KiB) |
| `violations.jsonl` | the complete, immutable violation list `get_violations` pages |
| `stdout.log`, `stderr.log` | the tool's output, verbatim |
| `heartbeat` | refreshed every 30 s while the run's supervisor lives; an unfinished run whose heartbeat is over two minutes old, by the store filesystem's clock, reads `interrupted` |
| `prune-candidate` | left by the automatic prune (at each run start) on first finding a heartbeat stale; the run is deleted only if a later prune finds the heartbeat unchanged |
| `artifacts/nextest/panoptest_isolated/junit.xml` | the JUnit report of a recognized `cargo nextest run`, failure messages included |
| `artifacts/counts.json` | the counts a declared suite wrote |
| `artifacts/mutants.out/` | cargo-mutants' own output: `missed.txt`, `caught.txt`, `timeout.txt`, `unviable.txt`, `outcomes.json`, per-mutant `log/` |

The server resolves the registry per call: a `--root` pinned at launch
first, then the `root` named in the call itself, then the client's declared
roots, then its own working directory.

**Worktrees.** A server process keeps its launch directory for life, so a
session that moves into a git worktree mid-flight leaves the server serving
the original checkout. MCP defines `roots` for exactly this, and panoptest
asks for them when a session opens with `initialize` and the client declares
them. It does not ask a client that opens with `server/discover`, as
Claude Code 2.1.353 does, even when that client declares roots. The server
then uses the directory it was launched in, and its replies report the
client's roots as `declared: false`: read that as "not asked".

So say it in the call instead. `start_run` and `start_gate` take an optional
`root`, and it *binds*: the run resolves the registry of the tree you name,
whatever directory the server was launched in — a channel that needs nothing
from the client but the call it was already making. A path with no registry,
or one across a worktree boundary, is a named error rather than a silent bind
to some other tree. `expected_branch` covers the other half, where the root
is right and the checkout is not. Both refuse the call outright instead of
recording a run, and a launch `--root` that contradicts a call `root` is an
error naming both trees. Pinning `--root <DIR>` at launch, or starting the
session inside the worktree, still work.

When nobody passes anything, what panoptest guarantees is that a wrong
binding is never silent.
Every run records the config root and the git HEAD, branch, dirty flag and
worktree it measured; `run_status` reports what the server is bound to now,
whether the run you are reading came from that same tree, and — when the
client's roots were not followed — why. Reads of runs this server started
follow those runs' own trees, so they keep working even once nothing resolves
a binding any more; `run_status` reports that as
`binding.outcome: "unresolved"` with the reason, rather than failing — or,
for a run bound by its own call's `root` on a server with no binding of its
own, `binding.outcome: "call_bound"`, which is the recommended setup and
carries no error. Registry discovery also refuses to
climb out of the git worktree it starts in, so a worktree without its own
`panoptest.toml` is an error naming `panoptest init` rather than a silent
bind to the parent checkout.

## Metrics (experimental)

With metrics on, every finished suite run is tallied in a metrics ledger,
so you can ask whether panoptest has been helping, and how: `panoptest
metrics`, or the `get_metrics` MCP tool. **A registry records nothing
unless it enables metrics** (or `PANOPTEST_METRICS=on` is set), and the
`panoptest.toml` that `panoptest init` writes does: it holds `[metrics]
enabled = true`. An existing registry opts in with that line. To record
nothing, set `enabled = false`. `PANOPTEST_METRICS=on` or `off` overrides
the registry either way, for whoever sets it. A registry that uses the
`[metrics]` table does not load in panoptest 0.5 or earlier — upgrade
every machine that runs the registry before adding it, or start with the
environment variable, which older versions ignore. It reports:

- **runs by verdict**, per suite;
- **instrument errors by reason** — `zero_selected` and `zero_mutants` are
  runs that would have read green while measuring nothing;
- **mutation gaps**: a *gap* is a missed mutant, named by its file and
  description without line or column, so the name survives code moving.
  `gaps.found` counts gaps that opened; `gaps.closed` counts gaps the
  *same suite, with the same arguments*, caught again **at the same
  `line:col`** after the tree's content changed — usually a test that got
  stronger. That holds for diff-scoped sweeps too: re-sweeping the same
  diff after adding a test catches the same mutant in the same place.
  `gaps.closed_any_scope` adds catches after a change by a different suite,
  or by the same suite somewhere else (`caught_elsewhere`: the code moved,
  another occurrence of the same name was caught, or an occurrence was
  deleted since the miss, so a sibling may sit in its place). Quote the two
  together: the strict count runs low by design. A catch on unchanged
  content (`caught_unchanged`, a flaky test) or without a fingerprint or
  position (`unverified`) is reported apart and never counted as a fix,
  and a gap that is never generated again — its code deleted, or
  excluded — never closes.

What `closed` cannot rule out: the fingerprint covers the config root's
whole subtree, so a flaky test that passes after an unrelated edit also
lands there, and so can a catch whose intervening evidence was lost — a
sweep that timed out or recorded no observations, or a damaged or deleted
day. A catch is a test *failing*, so a test that fails for no good reason
counts too: any sweep that runs more than one mutant at once
(`CARGO_MUTANTS_JOBS`, or `--jobs` in the suite's arguments) can load the
machine enough to kill a test, so check such sweeps with
`scripts/mutants-attribution.py`.

The counts show tests getting stronger, not bugs prevented: a gap is a
place a bug could hide, not one that did.

**Where.** By default in the repository's shared git directory,
`<git common dir>/panoptest/metrics/`, so every worktree feeds one history
that outlives the worktree (outside git, `.panoptest/metrics/`). Override
it per repository in `panoptest.toml`, or per person in the environment;
the environment wins:

```toml
[metrics]
enabled = true          # off unless true (or PANOPTEST_METRICS=on)
dir = "/var/lib/panoptest/myrepo"   # relative paths are from the config root
```

`PANOPTEST_METRICS=on|off` and `PANOPTEST_METRICS_DIR=<absolute path>`
override `enabled` and `dir`. In the repository's own directory (its git
directory or `.panoptest/`) every entry counts, so a moved or renamed
repository keeps its history. A `dir` outside the repository may be shared
by several, so there only entries recorded under this repository's path
count, and `other_repos` says how many were left out — after a move, this
repository's own older entries among them. A directory inside the worktree must be
under `.panoptest/`: anywhere else, every later run would read its own
metrics as a dirty tree. A metrics failure is reported on stderr and never
changes a run's verdict or exit code.

If git cannot answer for a tree that has a `.git` at or above its root
(for example: no commit yet, git missing from `PATH`, a configuration file
it cannot read, an ownership refusal), the default location falls back to
`.panoptest/metrics/`, apart from the repository's shared history.
`panoptest run` and `panoptest metrics` then warn on stderr, naming the
`.git` they found, and the summary carries the same text as `warning`.
`panoptest check` prints it once per member suite, like any other metrics
message. The search for `.git` is the filesystem's, not git's: git's
discovery limits, such as `GIT_CEILING_DIRECTORIES` and filesystem
boundaries, do not stop it, so the warning can name an outer `.git` that git
would not use for this tree.

**Files.** One `YYYY-MM-DD.jsonl.gz` per UTC day, one JSON object per
line: read them with `zcat`, `zgrep` or `zcat … | jq`. The current day
grows one gzip member per run; a day two or more days old is recompressed
in place as one stream (about 12x smaller than plain JSON); a day holding
damage is left as written. Nothing is deleted automatically — prune old
days with `find -mtime` or cron if you want to. Deleting history changes
the counts in both directions: a
closure whose miss is gone is lost, and a gap open since before the cut is
counted as found again on its next miss — and losing a miss in between
can turn a flaky catch into `closed`.

**Cost.** Before each mutation sweep panoptest takes a content
fingerprint of the tree with git plumbing — no index refresh, no git
objects written; clean filters run as for `git status`, so git-lfs may
cache a changed LFS file — and asks cargo for the workspace root, both at
once: about 70 ms on a large repository, and never more than 30 s
together. A sweep whose queries run out of that time runs as usual, but
unrecorded, with one line on stderr. In a year of 50 sweeps and 200 other
runs a day, the ledger is about 4 MB and `panoptest metrics` answers in
about 0.2 s.

## Stability

Until 1.0, the surfaces panoptest itself defines are frozen — they change
only additively, and every addition is named in the
[changelog](CHANGELOG.md):

- the meanings of the [exit codes](#exit-codes-frozen);
- the registry format, `schema = 1`, including the declared parser's
  `PANOPTEST_COUNTS_FILE` variable and its two-key counts file;
- the verdict vocabulary: `met` / `violated` / `instrument_error`, and the
  `reason` strings (new reasons may be added);
- the MCP tool names, their input schemas (new optional inputs may be
  added), their structured results (new fields may be added), and the
  8192-byte caps;
- the refusal codes `root_mismatch` and `branch_mismatch`.

Not frozen: the MCP protocol layer, which comes from the library panoptest
is built on (rmcp). That is the handshake and version negotiation, methods
panoptest does not offer, the limit on message size, the way a tool's output
schema is written, and the answers and exit codes for input outside the
protocol. `panoptest mcp` gives no verdict: its exit code says only whether
the server started and its session ended cleanly. A library update can
change any of these, and the changelog names the changes we know of.

A release may also correct how panoptest reads a tool's output, so that the
same output gets a different verdict or reason. The changelog flags each
such correction as a behaviour change.

The `[metrics]` keys `enabled` and `dir` are part of `schema = 1` and
frozen with it. Experimental, outside the freeze until the changelog says
otherwise: `panoptest metrics` and its JSON, the `get_metrics` tool's
response shape, the `PANOPTEST_METRICS` and `PANOPTEST_METRICS_DIR`
variables, and the metrics files' format.

Everything else — the compact text output, the run-store layout beyond
the files listed above, the Rust library API (internal; the crate is
published for its binary) — may change in any 0.x release.

Registry tables refuse unknown keys, so a `panoptest.toml` that uses a key
added in a later release is rejected by an older binary with an error
naming the key. The changelog says which release added each key.

## Non-goals (v0)

Coverage, flake detection, watch mode, remote execution, being a test
framework, replacing your runner. LLM summarization of stored output is
planned post-v0 — OFF by default, via a user-configured OpenAI-compatible
endpoint, with deterministic pre-trimming.

## Related work

panoptest is Rust-first: its structural parsers read cargo-nextest and
cargo-mutants, and anything else runs through a generic exit-code parser
that marks its verdicts as weak evidence, or hands over its own test counts
through the declared parser. What it adds:

- **"The instrument measured nothing" is a verdict.** Zero tests
  selected, zero mutants generated, a baseline already failing: each reads
  `instrument_error`, never a pass and never a failure.
- **`expect = "fail"` is a contract.** The run must select at least one
  test and see at least one fail, so a splice-and-check harness cannot pass
  on a no-op.
- **Mutation suites are ordinary gate members**, run in order beside test
  suites, under one verdict and one exit code.
- **Violations are kept whole and read in bounds**: an immutable
  `violations.jsonl` per run, paged over MCP, with a five-item preview in
  status reads.
- **Long runs never block an MCP turn.** `start_run` returns a run id at
  once, and the caller polls.

Neighbouring projects cover parts of this, as each describes itself:

- **[verdict-mcp](https://github.com/Dgotlieb/verdict-mcp)** replaces an
  agent's `pytest` shell-outs with an MCP server: compact typed verdicts,
  failure fingerprints with a `preexisting` flag, tests selected by the
  working-tree diff, runs in an ephemeral container by default, and full
  tracebacks on demand. It covers Python (pytest, plus ruff and mypy); for a Python
  project it is the closer fit.
- **[mcp-testbed](https://github.com/anthonys1760/mcp-testbed)** gives an
  agent an isolated workspace and a deterministic pass/fail verdict over
  MCP, reading `node --test`, TAP, Jest, Vitest and Mocha output. It shares
  panoptest's caution: a run killed on timeout is never a pass, and output
  no parser recognises reports null counts rather than a guess.
- **[mutmut-mcp](https://github.com/wdm0006/mutmut-mcp)** runs mutation
  testing with mutmut 3.x over MCP for Python, listing surviving and
  uncovered mutants and ranking them by likely materiality.
- **The [in-toto Test Result predicate](https://github.com/in-toto/attestation/blob/main/spec/predicates/test-result.md)**
  and **[`kosli attest junit`](https://docs.kosli.com/client_reference/kosli_attest_junit)**
  record a test run for a software supply chain after the fact: in-toto as
  a schema with a `PASSED` / `WARNED` / `FAILED` result, Kosli by reporting
  JUnit XML results as an attestation. They record a result; panoptest is
  concerned with whether the result measured anything.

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
