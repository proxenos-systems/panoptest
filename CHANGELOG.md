# Changelog

All notable changes to panoptest are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[SemVer](https://semver.org/).

## [Unreleased]

First-run fixes ahead of the first public release. Records stay
`schema = 1`, and every addition is additive.

- Builds of this unreleased line report `0.6.0-dev`, so they can't be
  mistaken for 0.5.0, which refuses a registry that uses `[metrics]`.

- **Metrics (experimental, off by default).** With `[metrics] enabled =
  true` — which `panoptest init` now writes — or `PANOPTEST_METRICS=on`,
  every finished suite run is tallied in a ledger in the repository's
  shared git directory
  (`<git common dir>/panoptest/metrics/`), so every worktree feeds one
  history that outlives it. `panoptest metrics [--since DATE] [--json]` and
  the new `get_metrics` MCP tool report runs by verdict, instrument errors
  by reason, and mutation gaps: missed mutants found, and those the same
  suite later caught at the same `line:col`, with none of its occurrences
  gone, after the tree's content changed (`gaps.closed`), or any suite
  caught anywhere after a change
  (`gaps.closed_any_scope`). Catches on unchanged content are reported
  apart and never counted as fixes.
  Files are `YYYY-MM-DD.jsonl.gz`, one JSON object per line, and closed
  days are recompressed in place. A moved or renamed repository keeps its
  history in its own directory; a shared `dir` counts only entries
  recorded under this repository's path and reports the rest as
  `other_repos`. A metrics failure is reported on stderr
  and never changes a verdict or exit code. Experimental, outside the
  freeze: the command and its JSON, the `get_metrics` response shape, the
  `PANOPTEST_METRICS` / `PANOPTEST_METRICS_DIR` variables, and the file
  format.
- New registry table `[metrics]` with two keys, frozen with `schema = 1`:
  `enabled` (bool) and `dir` (a path, relative to the config root or
  absolute). A registry that uses them does not load in 0.5 or earlier.
- New MCP tool `get_metrics` (`root`, `since`), capped at 8192 bytes. The
  tool name and parameters are additive; its response shape is
  experimental, as above.
- Before a mutation sweep, with metrics on, panoptest takes a content
  fingerprint of the tree (git plumbing only: no index refresh and no git
  objects written; clean filters run as for `git status`, so git-lfs may
  cache a changed LFS file) and asks `cargo locate-project` for the
  workspace root, both at once: about 70 ms on a large repository, and
  never more than 30 s together. Past that the sweep runs unrecorded, with
  one line on stderr.
- New dependency: `flate2` (pure-Rust backend), for the metrics files.
- Metrics warn when they fall back to `.panoptest/metrics/` although a
  `.git` sits at or above the tree. When git gave no answer (for example: no
  commit yet, git unreachable, a configuration file it cannot read, an
  ownership refusal), runs were tallied apart from the repository's shared
  history without a word, while `panoptest metrics` reported
  `no runs recorded`. `run` and `metrics` now say so on stderr (`check`
  once per member), and the summary gains a `warning` field.

- New parser `declared`, for a suite whose own script runs the tests: it
  was limited to `generic`, which records no counts and grades `weak`.
  panoptest names a fresh file in `PANOPTEST_COUNTS_FILE`
  (`artifacts/counts.json` in the run directory); the script writes
  `{"run": N, "failed": M}` there and exits 0 when no test failed, non-zero
  when one did. The counts are judged like nextest's, with strong evidence
  and `zero_selected` at zero tests, whatever the exit code. A missing or
  malformed file, or one that is not a regular file (a named pipe is
  refused without waiting on it, tested on Unix; a symbolic link is
  refused), reads `unparseable_output`, and an exit that disagrees with the
  counts reads `tool_error`, as does a run killed by a signal on Unix. The
  parser name, the variable and the two-key file are frozen with
  `schema = 1`; a registry that uses `declared` does not load in 0.5 or
  earlier.
- `expect = "fail"` is accepted with `parser = "declared"`, whose counts
  prove selection. It is still refused with `generic`.

- Reading a tree's state (its `dirty` flag, before every run and for
  `panoptest metrics`) no longer refreshes git's index: the `git status`
  behind it runs with `GIT_OPTIONAL_LOCKS=0`, so it never takes
  `index.lock` beside another git command.
- A suite whose cargo subcommand is not installed reads `instrument_error`
  with the new reason `tool_missing`. cargo exits 101 when it cannot find
  `cargo-nextest` or `cargo-mutants` — the code nextest uses for a failed
  build — so a missing cargo-nextest read `build_failed`, telling a new user
  their build was broken, and a missing cargo-mutants read
  `unparseable_output`. Both parsers now recognise cargo's own
  ``error: no such command`` line at exit 101 first — coloured or not, and
  for any subcommand, so a missing wrapper such as cargo-llvm-cov counts —
  and the compact report says the subcommand is not installed. Behaviour
  change: the same output gets a different reason than in 0.5.
- The `panoptest init` example is a working registry once uncommented: its
  gate named a `mutants` suite the example never defined. The example now
  defines one.
- `panoptest init --mcp` also writes the `.mcp.json` that registers
  `panoptest mcp` with Claude Code, and leaves an existing `.mcp.json`
  untouched (it prints the entry to add instead). It also works in a repo
  that already has a `panoptest.toml`, which it leaves alone.
- A tail read (`panoptest output --tail`, `get_output` with `tail`) whose
  byte cap cuts a line inside a multi-byte character no longer ends that
  line with a newline, which passed the cut line off as whole. It now ends
  exactly as a forward read of the same line does.
- A registry may extend a suite with dotted keys after a deeper header
  created it implicitly (`[suite.a.env]`, then `[suite]` with
  `a.cmd = …`), as the TOML spec allows. It was refused as a duplicate key
  before the update to toml 1.x. Additive: nothing accepted before is
  refused now, but such a registry does not load in 0.5 or earlier.
- The README gains a Quickstart with prerequisites and the tested tool
  versions, a CLI reference, platform notes, and a Stability section. What
  panoptest itself defines is frozen until 1.0; the MCP protocol layer,
  which comes from the rmcp library, is not.
- The README no longer says that Claude Code lacks `roots`. Claude Code
  2.1.353 declares them, but opens its session with `server/discover`, and
  panoptest asks for roots only in a session opened with `initialize`. For
  such a client panoptest's replies say `declared: false`, which means "not
  asked". Pass `root` in the call.
- The design records moved: `docs/kickoff-v0.md` is now
  `docs/design/kickoff-v0.md`, and the findings in `docs/future/` are now in
  `docs/design/findings/`. The repository gains CONTRIBUTING.md,
  SECURITY.md, a code of conduct, issue and pull-request templates, and a
  Related work section in the README.
- The crate is ready for crates.io (`publish = true`); publishing it is a
  separate step. The package carries `src/`, the README, this changelog,
  the licences and `Cargo.lock`, and nothing from `tests/`, `docs/`,
  `scripts/` or `.github/`, so `cargo test` needs a checkout of the
  repository, not the unpacked crate. CI checks the file list against
  `.github/package-list.txt` and runs `cargo publish --dry-run`.
- The Rust library API is documented as internal and unstable (crate docs,
  as the README's Stability section already said): the crate is published
  for its binary, and the library may change in any 0.x release.
- Dependency updates in `Cargo.lock`: time 0.3.55, tokio 1.54.1,
  serde_json 1.0.157 (RUSTSEC-2026-0649, -0650 and -0659), toml 1.2.3 and
  regex 1.13.2; serde 1.0.230, off the yanked 1.0.229; chacha20 0.10.2,
  off the yanked 0.10.1; and pin-project-lite 0.2.19, off the yanked
  0.2.17. `Cargo.toml` now requires time 0.3.18 or later and serde_json
  1.0.157 or later, so a build without the lockfile cannot resolve older
  ones. A valid registry parses as before.
- The MCP server moves to rmcp 3.16.0, past RUSTSEC-2026-0457, -0461 and
  -0462. All three are in rmcp's OAuth and HTTP code, which panoptest does
  not build. Tool names, descriptions, input schemas and structured results
  are unchanged. The protocol layer, which is rmcp's and not frozen (README,
  "Stability"), now answers some requests differently, including:
  - `initialize` asking for protocol 2026-07-28 is answered 2025-11-25:
    that version has no `initialize`, and a client opens it with
    `server/discover`, which works as before.
  - Replies in those sessions no longer carry `resultType`, `ttlMs` or
    `cacheScope`, which belong to 2026-07-28.
  - The output schemas of `get_output`, `get_violations`, `list_suites`,
    `list_gates` and `get_metrics` now list as required the nullable
    fields that panoptest always sends.
  - `resources/list`, `resources/templates/list`, `prompts/list` and
    `completion/complete`, which panoptest does not offer, answer "method
    not found" instead of an empty result.
  - `tools/call` with `"arguments": null` is refused as invalid
    parameters. It was read as no arguments; leave the field out or send
    `{}`.
  - `tools/list` with a cursor is refused: the list has one page, and
    panoptest never issues a cursor.
  - A request line over 16 MiB is refused, and some malformed requests get
    a different answer. A last line with no newline is dropped unanswered.
  - `panoptest mcp` exits 0 when a session it opened ends with the client's
    disconnect, and 1 when the client leaves before any session is open.
    rmcp 3.16.0 opens no session for `server/discover` alone, or for a
    request whose protocol version it refuses, so a client that sends only
    those and disconnects now gets exit 1, not 0. For input outside the
    protocol's normal use, other exits changed too, in both directions.
    Measured examples, not a full list: exit 1, not 0, when the only
    request is a valid `initialize` that has no final newline or is over
    16 MiB; exit 0, not 1, when a notification or a request without `_meta`
    comes before an `initialize`. A client that opens a session with whole,
    well-formed requests of ordinary size in the protocol's order, and
    reads the replies, got the same exit codes as before in every opening
    compared.
- CI (contributors): every action is pinned to a commit.
  - One `ci-gate` job passes only when every other job succeeded. It is the
    job for a branch ruleset to require.
  - New jobs build every target on Rust 1.88 (the `rust-version`) and run
    cargo-deny on licenses, bans and sources (`deny.toml`). Advisories run
    nightly and never block a PR.
  - Each OS runs `check verify`, as CONTRIBUTING.md lists. The Windows leg
    makes sure `python3` resolves by that name. nextest never retries a
    test.
  - `scripts/review-probe.py` checks the Claude review's posture on every
    PR.
  - The `package` job has a 30-minute timeout, as every other job has one.
- Claude review (contributors):
  - claude-code-action moves to 1.0.298, which bundles Claude Code
    2.1.345.
  - The review's tool posture is now a managed policy that the job writes
    to `/etc/claude-code` before the action runs. No workspace file,
    action input or command-line flag can widen it. It keeps the
    session out of auto mode, which the action asks for from 1.0.296. It
    also turns off every hook, MCP server and connector, and leaves the
    session only the built-in tools it needs. It pins the API endpoint
    and the subprocess credential scrub, so project settings cannot move
    either. `claude_args` carries only the model, so the instructions it
    appended to the system prompt are now part of the review's prompt.
    Caveat: settings delivered from the server to the token's
    organization are also managed, rank above this file, and by default
    would supply most keys in its place (env and a few others are still
    read from every managed source). None are set.
  - The review's OAuth token is an environment secret, not a repository
    secret. The review's session takes it from the `review` environment,
    which only `main` can deploy to, so a run from any other ref gets no
    token. CI's layer-3 sessions take it from `review-probe`: an admin
    approves each run, after reading the workflow diff. The session stops
    at once if the token is empty, as it is when the secret is missing.
  - The session refuses a model input that is not a model alias or ID,
    whichever workflow calls it.
  - The review is withheld unless the session's record shows it ran in
    default permission mode: at least one init message, and every one
    saying `default`. The status comment says why, and quotes nothing
    from the record.
  - The review now deletes every REVIEW.md a pull request supplies, as it
    does with CLAUDE.md and AGENTS.md, since the review skill follows
    them. The docs do not say whether the skill reads REVIEW.md from the
    working tree or from the reviewed commit; the deletion covers the
    working tree.
  - Fetching main's AGENTS.md now fails the review if the fetch fails or
    the file is not a regular file.
  - The prompt says the working-tree AGENTS.md is main's copy, so a
    section a PR adds is no longer reported as missing.
  - A pull request from a fork gets no Claude review. The request's parse
    job refuses one with a reply, so no review job starts and nothing of
    the fork's is checked out; no real fork's pull request has tested the
    refusal yet. The status comment names why any other run did not
    complete.
  - The session runs in its own reusable workflow, which takes the calling
    job's token. CI runs it on every pull request that changes the
    review's posture, over a careless configuration planted in the
    runner's user settings, and checks the session's record: default
    mode, only the review's tools, no MCP server, nothing planted ran, and
    each call refused (as the record's permission denials show) or
    allowed as expected. The record is uploaded with the names of slash
    commands, skills, plugins and agents replaced by their counts. Such a
    pull request from a fork or from Dependabot gets no token and fails:
    it is carry-only, and a maintainer carries the change in a branch of
    this repository.
  - `scripts/review-probe.py` pins `claude-review.yml` and
    `claude-review-session.yml` whole, by sha256, so an edit to either
    updates the pin in the same PR. It pins the claude-code-action files
    whose reading the review relies on the same way, by the sha256 of
    their bytes at the action's pin: a tripwire, not a reading, so a pin
    bump that changes one fails until a person re-reads it. The modules
    those files import are not hashed. It also lints every workflow line by
    line, with no YAML parser: each `secrets` or `github.token` reference
    in a one-line expression, each plain mention of `pull_request_target`
    or `workflow_run`, and each plain `write` permission. Only the
    review's jobs and CI's layer-3 calls may name a secret, each only its
    own, and only the session job names an environment, with the one line
    the probe holds. It is a lint against careless edits, not a guarantee:
    a workflow in a shape it does not expect, deliberately or not, can
    pass it. The boundary is that `review` deploys only from `main`, so
    what merges is the gate and a maintainer reads every workflow diff
    before merging; that each
    `review-probe` run waits for the repository admin's approval, given
    after reading the workflow diff; and that a fork's run gets no secret.
    The probe also fails when the repository tracks a `.claude/`,
    `.mcp.json` or `.claude.json`, at any depth: CI's session never sees
    the project scope.

## [0.5.0] — 2026-10-04

Nine fixes from a field run in which agents drove panoptest over MCP
against a few dozen third-party repositories. Each finding, with its
evidence and the option chosen, is in `docs/design/findings/`; the
contract changes are recorded in the v0.5 amendment section of
`docs/design/kickoff-v0.md`. Records stay `schema = 1`, and every addition
is additive.

- A fail-fast nextest run no longer reads as panoptest failing. nextest's
  default profile stops after the first failure and summarises
  `1/4 tests run:`, which the summary parser could not read, so a plain
  test failure behind a wrapper panoptest does not recognise (such as
  `cargo +stable nextest run`) was recorded as `unparseable_output`. It now
  reads `violated`, and `TestCounts` carries `not_run` — the selected tests
  nextest cancelled — whenever nextest reports a cancellation, on the junit
  path too, so a partial count cannot pass for a census of the suite.
- A suite that does not build reads `build_failed`, and one whose test
  binaries cannot be listed reads `list_failed` (nextest exit 101 / 104),
  instead of `unparseable_output`, which pointed at panoptest's parser for
  a broken build. `unparseable_output` is kept for output panoptest
  genuinely could not read.
- A `mutant_timeout` record keeps what the sweep measured. cargo-mutants
  exits 3 when any mutant times out, and that stays an instrument error —
  a timed-out mutant has no verdict — but the record now carries the missed
  mutants and, marked `timeout: `, the timed-out ones, so `get_violations`
  pages them instead of returning nothing for a run with known survivors.
- `run_status` reports `binding.outcome: "call_bound"` for a run bound by
  its own call's `root` on a server with no binding of its own — the
  recommended setup — instead of an `unresolved` note carrying a
  registry-discovery error and `panoptest init` advice for a problem the
  caller did not have.
- `get_output` pages. It takes an `offset` and returns `next_offset`, so a
  stream of any size can be read whole in pages under the unchanged 8 KiB
  cap; without `grep` the pages reassemble the stream exactly. `run_status`
  says when its five-item violation preview is not the whole list
  (`more_violations`, naming `get_violations`), and the README now
  documents where a run's artifacts live.
- A `spawn_failed` run names the `PATH` it searched, in the error and in
  the run's `stderr.log` (the one place an MCP caller can read it). The
  README explains that suites inherit the environment the MCP server was
  launched with, which a client may filter, and that the fix belongs in the
  client's server configuration rather than in the committed registry.
- Run liveness is read from a heartbeat. The process supervising a run
  rewrites `<run_dir>/heartbeat` every 30 s, and any other reader treats an
  unfinished run as running while that file is at most two minutes old and
  interrupted after — whatever the run's age. A run killed ten minutes in
  no longer reads running for the rest of an hour, a long mutation sweep no
  longer reads interrupted after one, and `prune` never deletes a run whose
  heartbeat is fresh. Mtime, not a pid, so it holds for a store read from
  another host or namespace — and the mtime is judged by the store
  filesystem's own clock, read from a probe file, with `prune` deleting
  only after seeing a heartbeat stale and unchanged twice, so a skewed
  reader clock can neither misread nor delete a live run. Records without a
  heartbeat file keep the old one-hour rule.
- An opt-in artifact budget: `artifact_budget` on a suite, or as a
  `[limits]` default, caps what one run may write into its run directory.
  Past it, the tool's process group is killed and the run reads
  `artifact_budget_exceeded`. Off by default; the README shows the 20 GB
  looping-mutants run that motivates it.
- panoptest's own tests are hermetic. Every fixture `git` call runs with an
  empty global and system config, so a developer's `commit.gpgsign` no
  longer fails the suite, and git fixtures are drop-guarded, so they are
  removed even when a test fails.
- No new dependencies.

## [0.4.2] — 2026-08-23

- `list_suites` and `list_gates` are usable again from a strict MCP client.
  Both returned their listing as a bare JSON array in `structuredContent`,
  which MCP specifies as an object; a client that validates the response
  rejects the whole call, so the two tools read as broken rather than as
  returning an odd shape — Claude Code refuses them with a schema error and
  the caller never sees the registry. Each listing is now wrapped in an
  object under the name of what it lists: `{"suites": [...]}` and
  `{"gates": [...]}`. The element shape inside is unchanged, and this is a
  patch rather than a minor because the previous shape was unusable by any
  spec-conformant consumer — there was nothing compatible to break. The
  guard is the advertised `outputSchema`, which is what a client validates
  against and which covers every tool, run or not.

## [0.4.1] — 2026-08-18

- Reads of a run this server started no longer require a live binding they do
  not use. `run_status`, `get_output`, `get_violations` and `cancel_run` each
  resolved a registry before consulting the run's own tree and failed on it,
  so a session that moved into a git worktree with no registry of its own
  could not read back a run it had started seconds earlier — the precise
  situation the worktree work exists for, and the opposite of the v0.3
  promise that reads follow the run rather than the binding. The registry is
  now resolved only when the run's tree is unknown, which is the one case
  that genuinely needs it: a run this server never started is findable only
  through the live binding, so that failure stays fatal rather than guessing
  at a store. The defect predates 0.4.0; 0.4.0 widened its reach by letting a
  server launched outside any registry start runs it then could not read. A
  read of a known run no longer costs a `roots/list` round trip either.
- `run_status`'s `binding` is now a tagged outcome. `outcome: "bound"` carries
  exactly the fields it always did, so existing readers are unaffected;
  `outcome: "unresolved"` carries `detail` — the resolution error verbatim,
  naming the tree and the fix — for the case where the run reads perfectly
  well but nothing resolves a current binding to compare it against. Dropping
  the key instead would have been honest that there is no binding and silent
  about why.

## [0.4.0] — 2026-08-18

- `start_run` and `start_gate` take an optional `root`, and it binds: the run
  resolves the registry of the tree the caller names, not of the directory
  the server was launched in. This is the fix v0.3 could not reach. MCP
  defines `roots` for exactly this and Claude Code does not implement it
  ([anthropics/claude-code#3315](https://github.com/anthropics/claude-code/issues/3315),
  closed as *not planned*), so a server launched in one checkout stayed bound
  to it for life; a tool argument carries the same information over a channel
  no client can fail to support, and needs nothing from the host but the call
  it was already making. The path resolves through the same upward search
  under the same worktree boundary as every other surface, so a stale or
  hallucinated `root` is a named error rather than a silent bind to the wrong
  tree — as is a relative path (which could only resolve against the server's
  own stale directory) or one that is not an existing directory. Records gain
  `root_source: "call"`.
- Resolution order is now the launch `--root`, else the call's `root`, else
  the client's declared roots, else the upward search. A launch pin and a
  call `root` that resolve *different* registries is an error naming both
  trees rather than a silent override in either direction: two deliberate
  bindings that disagree are exactly the contradiction this tool exists not
  to paper over. They are compared by resolved registry rather than as
  spelled, so a subdirectory of the pin — or a detour through `..` — agrees
  with it; on agreement the pin is what bound, and the record says so.
- `start_run` and `start_gate` also take an optional `expected_branch`, which
  catches what `root` cannot: the tree is right and the checkout is not. A
  mismatch names the expected branch, the actual one, and the resolved root.
  A detached HEAD is refused naming the detachment, and a tree with no git
  provenance is refused as unverifiable — a record may honestly state that
  provenance is absent, but an assertion that passes vacuously has answered a
  question nobody could check.
- Both refusals are errors at the call boundary, never `InstrumentError`
  records: a run refused before it started measured nothing and has no store
  it could honestly appear in — writing one into either candidate tree would
  put evidence about a run in a tree it never touched. The reason strings
  `root_mismatch` and `branch_mismatch` appear verbatim and are contract, as
  verdict reasons are.
- Every MCP tool now refuses unknown arguments instead of ignoring them. A
  misspelled `expected_branch` would otherwise silently disable the assertion
  it was meant to make, leaving the caller believing a guard is armed that
  never was; and a `root` offered to a read — which deliberately follows the
  run's own tree — would be dropped rather than answered.
- The tool descriptions now instruct the caller to pass its working
  directory. That is the delivery mechanism rather than documentation: it
  rides the schema every client fetches, which is what reaches the callers
  `roots` could not.
- No new dependencies.

## [0.3.0] — 2026-08-17

- The MCP facade now resolves its registry from the client's declared
  `roots` rather than from its own working directory, falling back to the
  old upward search when a client declares none. A server process keeps the
  directory it was launched in for its whole life, so once a session moved
  into a git worktree the facade went on serving the original checkout —
  running real suites against the wrong tree and returning a confident green
  about it. The answer is pulled on every call and deliberately not cached:
  a host broadcasts `roots/list_changed` when its added directories change
  but not when the session simply changes directory, so a cache keyed on
  that notification would go stale exactly when it mattered. All `roots`
  handling is confined to a single function, since SEP-2577 deprecates the
  mechanism with no successor in the SDK yet.
- Known limitation, and the honest scope of the above: **Claude Code does
  not implement `roots`.** Version 2.1.234 advertises no such capability and
  never answers `roots/list`
  ([anthropics/claude-code#3315](https://github.com/anthropics/claude-code/issues/3315),
  closed as *not planned*; earlier versions advertised it and then hung), so
  there the binding still cannot follow a session into a worktree. Start the
  session in the worktree, or pass `--root`. A client that advertises roots
  and then does not serve them costs one stall per session rather than one
  per call — the non-answer is remembered, since a capability is fixed for
  the life of a connection.
- Registry discovery no longer walks out of the git worktree it starts in.
  Worktrees commonly sit *inside* the checkout they branch from, so a
  worktree without its own `panoptest.toml` used to resolve the parent
  checkout's — the same wrong-tree verdict, reachable with no MCP involved
  at all. It is now a named error pointing at `panoptest init`. Outside a
  repository, or with git unavailable, discovery is unbounded as before.
- Run records gain `context`: the resolved `config_root`, how it was chosen
  (`cwd` | `flag` | `client_root`), and a best-effort git block with `head`,
  `branch`, `dirty`, `worktree_root`, and `common_dir`. The last two name a
  checkout exactly — two worktrees of one repository share the common dir
  and differ in the worktree root. `dirty` is recorded because a run
  measures the working tree rather than the commit; panoptest's own run
  store is excluded from that check so it never reads its own artifacts as
  tree changes. Records remain `schema = 1`; pre-0.3 records read back with
  no context and are not migrated.
- `run_status` gains a `binding` object beside `state` and `record`, naming
  the root the server is bound to now, how it was chosen, and whether the
  run being read measured that same tree. `record` is untouched and stays
  byte-identical to the CLI's `--json`. `start_run` and `start_gate` return
  the run's context with the id, so a wrong binding shows up at bind time
  rather than after a verdict.
- Reads of a run started by this server follow that run's own tree, so
  polling and output retrieval survive a mid-session move; an unknown run
  now names the tree that was searched instead of only saying it is missing.
- New global `--root <DIR>` binds the registry deliberately, bypassing both
  the upward search and the worktree boundary.
- No new dependencies: git is invoked as an argv array through
  `std::process::Command`, and provenance is best-effort throughout.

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
  design document (`docs/design/kickoff-v0.md`).

<!-- Compare links use only the tags that exist. 0.3.0, 0.4.0, 0.4.1 and
0.4.2 have no tags yet; once they do, add their links and narrow 0.5.0's
to v0.4.2...v0.5.0. -->

[Unreleased]: https://github.com/proxenos-systems/panoptest/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/proxenos-systems/panoptest/compare/v0.2.1...v0.5.0
[0.2.1]: https://github.com/proxenos-systems/panoptest/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/proxenos-systems/panoptest/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/proxenos-systems/panoptest/releases/tag/v0.1.0
