# PRD: caller-supplied binding — `root` and `expected_branch` on `start_run`

> Status: **adopted** and shipped in v0.4 (2026-08-18,
> `agent/v0-4-caller-supplied-binding`). Written 2026-08-17 at the close of
> v0.3 (`agent/v0-3-worktree-binding`), which shipped the visibility half of
> this problem. The contract now lives in the v0.4 amendment section of
> `docs/design/kickoff-v0.md`; this file is kept as the reasoning that
> produced it.
>
> The open questions below resolved as: **`expected_head` — declined**
> (YAGNI; callers rarely know their sha, and the detached-HEAD refusal
> already names it). **Matching pin and call root — accepted silently**,
> compared by resolved registry rather than as spelled, so a subdirectory of
> the pin or a detour through `..` agrees; the pin is what bound, so the
> record says `flag`. One question the PRD did not ask was settled too:
> every request now refuses unknown arguments, so a misspelled assertion
> cannot silently disable itself.

## Problem

v0.3 established, by measurement, that MCP `roots` does not work on
Claude Code: 2.1.234 advertises no `roots` capability and never answers
`roots/list` ([anthropics/claude-code#3315][3315], closed as *not
planned*). A session that moves into a git worktree mid-flight therefore
still binds to the checkout the server was launched in, and the server
cannot fix that from its side — the mechanism MCP defines for it is
unimplemented by the client, by decision.

v0.3's answer was to make the wrong binding *visible*: every record
carries the tree it measured, `run_status` reports the live binding and
whether the run being read matches it, and the worktree boundary turns
the commonest silent case into a named error. What remains is the gap
between visible and *loud*: a caller who never reads the `context` block
still gets a confident verdict about a tree it did not mean.

## The observation this proposal rests on

The roots protocol failed, but the tool arguments are a channel carrying
exactly the same information — and one no client can fail to support.
The harness will not answer `roots/list`, but the calling agent knows
its own working directory perfectly well and can simply say it in the
call. What died with #3315 is one transport for the caller's location,
not the possibility of learning it.

## Proposal

### P1 (the substance): a per-call `root` on `start_run` / `start_gate`

An optional `root` parameter that **binds** rather than merely asserts:

- The value is a directory; the registry resolves through the same
  `discover_root` walk-up, subject to the same worktree boundary. A path
  outside any registry, or whose registry sits across a worktree
  boundary, is the same named error it is everywhere else — a
  hallucinated or stale path cannot bind silently.
- Records gain `root_source: "call"`, a fourth `RootSource` variant
  beside `cwd | flag | client_root`. Additive; records stay `schema = 1`.
- Resolution order becomes: launch `--root`, else per-call `root`, else
  client roots, else the walk-up — with one sharp edge: a per-call
  `root` that resolves a different registry than a launch `--root` pin
  is an **error naming both trees**, never a silent override in either
  direction. Both are deliberate bindings; a contradiction between two
  deliberate bindings is exactly the kind of disagreement this crate
  exists to refuse to paper over.
- The tool description instructs the agent to pass its working
  directory. That instruction is the delivery mechanism: it rides the
  schema every client fetches, so it reaches precisely the callers the
  roots protocol could not.

This achieves the goal v0.3's roots path could not reach on Claude
Code — the binding follows the session — through a channel that needs
nothing from the client but the tool call it was already making.

### P2 (the complement): `expected_branch` as an assertion

An optional `expected_branch` on the same tools. After binding, if the
resolved tree's branch differs from the assertion, the call is refused
with an error naming the expected branch, the actual branch, and the
resolved root. It catches the case P1 cannot: the root is right and the
checkout is not — the caller believes `agent/fix-x` is checked out where
`main` actually is.

Root is the crisper identity and P1 carries it, so `expected_root` as an
*assertion* is subsumed: asserting a root you could simply bind to is
the weaker use of the same value. (`git` refuses to check one branch out
in two worktrees, so a root names a checkout exactly; a branch does
not name a tree at all until a root disambiguates it.)

## Failure semantics

A mismatch or unresolvable binding refuses the call — a tool error with
a message naming both sides — rather than producing an
`InstrumentError` record. The original framing placed a wrong binding in
the instrument-error class, and in spirit it is one; but an
`InstrumentError` is a *record*, and a run that was refused before it
started measured nothing and has no store to be recorded in. (Which
store would hold it — the tree the caller meant, or the tree the server
found? Either answer writes evidence into a tree about a run that never
touched it.) Refusal at the call boundary is the honest shape: loud,
attributed, and leaving no artifact that could later read as a run.

The reason string `root_mismatch` (and `branch_mismatch`) should appear
verbatim in the error message as contract, mirroring how `Reason`
strings are contract in records.

## Known weakness

An assertion or a binding parameter only fires when the caller passes
it, and the agent confused enough to need it is the one least likely to
volunteer it. The mitigations are the tool description (see P1) and the
fact that P1 degrades gracefully: an agent that omits `root` gets
exactly today's v0.3 behavior, visible-but-quiet, with the record to
prove what happened.

## Non-goals

- Reviving `roots`. The per-call path is kept *beside* the roots path,
  which still serves conforming clients; SEP-2577 deprecates roots with
  no successor, and all handling stays confined to one function.
- Per-call rebinding of *reads*. `run_status`/`get_output`/
  `get_violations`/`cancel_run` already follow the run's own tree
  (v0.3); a `root` on reads would let a caller redirect a read away from
  the store that holds the run's evidence.
- Any change to `record` — it stays byte-identical to the CLI's
  `--json` (honesty test 10).

## Acceptance sketch

1. `start_run{root: <worktree>}` from a server launched in the parent
   checkout runs the worktree's suites and records
   `root_source: "call"` with the worktree's git context.
2. `start_run{root: <dir with no registry>}` is a named error; nothing
   runs, nothing is recorded anywhere.
3. `start_run{root: X}` against a server pinned `--root Y` (X ≠ Y,
   different registries) is an error naming both.
4. `start_run{expected_branch: "b"}` where the bound tree has branch
   `a` is refused naming `a`, `b`, and the root; same call where the
   tree is detached is refused naming the detachment.
5. Omitting both parameters reproduces v0.3 behavior byte-for-byte.

## Open questions

- Should `expected_branch` be joined by `expected_head` (a sha prefix)?
  It is the only assertion that survives a detached HEAD, but callers
  rarely know their sha and often know their branch; possibly YAGNI.
- Whether a *matching* launch pin and per-call root (same resolved
  registry, different spellings) should be accepted silently — the
  `provenance::resolve` canonicalization suggests yes, cheaply.

[3315]: https://github.com/anthropics/claude-code/issues/3315
