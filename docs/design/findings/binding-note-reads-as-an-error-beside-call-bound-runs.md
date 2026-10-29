# `run_status` reports every call-bound run beside an unresolved-binding note that reads as an error

> Status: **fixed** in v0.5.0 (option 1). Found 2026-10-02 in a field
> run (an agent driving panoptest over MCP in a Linux VM guest). Still
> present on 2026-10-04 with `174f877` (the same tree as `b882f7b`),
> which shortened the note but kept its text.

## What happens

The README's recommended pattern for a server launched outside the tree
it measures is to pass `root` on `start_run`. When every run is bound
that way, the server itself never resolves a binding. So every
`run_status` reply carries `binding: {outcome: "unresolved", detail: …}`,
and `detail` is the registry-discovery error verbatim:
``no panoptest.toml found in `/workspace` or any parent directory; run
`panoptest init` at the repo root``. The record beside it is correct and
says `root_source: "call"`.

## Evidence

- The field run's MCP server was launched in a directory with no
  registry, and all runs passed `root`. In the onboarding pass (23
  repos, one client agent each), every agent flagged the note. In the
  mutation pass, 8 of the 10 agents listed it as friction, as an error
  or as "confusing noise". Every one of those runs had bound correctly.
- `binding()` (`src/mcp.rs:888-914`) returns `Binding::Unresolved
  { detail: error.message() }` whenever live resolution fails
  (`src/mcp.rs:891-895`). `run_status` always computes it
  (`src/mcp.rs:1102`, `:1129`). The message is
  `ConfigError::NotFound` (`src/config.rs:22-25`).
- The [0.4.1 change][cl] designed `unresolved` for a *moved* session: a
  run that reads fine after the caller moved to a tree with no registry
  of its own. That case is pinned by
  `mcp_reads_survive_a_move_into_a_registryless_worktree`. A server that
  never had a binding, serving runs that each carried their own `root`,
  is a different case, and the same words read differently there.
- #9's `174f877` removed the schema hint from this note. The one-line
  reason and its `panoptest init` advice remain.

## Why it matters

The note gives an imperative fix for a problem the caller doesn't have.
Following it, by running `panoptest init` in the launch directory, would
create a stray registry. That registry would then resolve as a live
binding that disagrees with every call-bound record
(`matches_record: false`), and the confusion would grow. A note that
every reader learns to ignore also stops working for the case it was
built for.

## Options

Option 1 was chosen (2026-10-04), with the outcome named `call_bound`.

1. **A distinct outcome for call-bound runs.** When the record's
   `root_source` is `call` and nothing else resolves, report that the
   run was bound by its call's `root` and that the server has no binding
   of its own to compare with. It would carry no error text and no
   advice.
2. **Check the run's own root again.** For a call-bound record, resolve
   the record's `config_root` as if it were the call `root`, and report
   `bound` / `matches_record` against that. This answers "does this tree
   still resolve to the same registry" without the server's launch
   directory.
3. **Reword only.** Keep `unresolved`, but drop the imperative from
   `detail` when it appears as a note beside a readable record, and
   keep the `panoptest init` advice for the error path.

[cl]: ../../../CHANGELOG.md
