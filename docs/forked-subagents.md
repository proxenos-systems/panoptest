# panoptest in forked subagents (one worktree each)

Written 2026-08-18 against panoptest 0.4.1; current as of 0.6. Consumer-facing: this is how a
workflow that forks subagents into separate git worktrees gets each of them a
verdict about *its own* tree.

## The contract

**Every `start_run` and `start_gate` a subagent makes must pass `root` — the
absolute path of that subagent's own worktree.** Nothing else changes. Reads
need no root at all.

## Why it is load-bearing

An MCP server process is started once per session and keeps the directory it
was launched in for its whole life. MCP defines `roots` so a client can tell a
server where the session actually is, but panoptest does not ask for them in a
session that opens with `server/discover`, as Claude Code 2.1.353 does. The
server cannot discover that a subagent moved.

So without `root`, a subagent in `agent/feature-a` gets a real run with real
output and a confident verdict — about the parent checkout. Green means someone
else's code is green, and that verdict is byte-for-byte indistinguishable from
a correct one.

Passing `root` binds the run to the tree you name, stores its evidence there,
and stamps the record `root_source: "call"` so the binding is provable.

## Setup, once per project

1. **Install** — see the README's Quickstart; `panoptest --version` must
   report 0.4.1 or later (per-call `root` is 0.4; the read behavior below is
   0.4.1; `call_bound` below is 0.5).

2. **Commit `panoptest.toml` at the repo root.** This is the step that is easy
   to miss. Registry discovery deliberately refuses to climb out of the
   worktree it starts in, so each worktree must carry its own registry;
   committing it means every worktree branched from that commit inherits one.
   A worktree forked from an older commit has none, and panoptest refuses the
   run rather than binding to the parent. That refusal is correct — do not work
   around it by pointing `root` upward.

3. **Register the server** in `.mcp.json` at the repo root:

   ```json
   { "mcpServers": { "panoptest": { "command": "panoptest", "args": ["mcp"] } } }
   ```

   Do **not** add `--root`. A launch-time pin plus a differing per-call root is
   a refused call naming both trees — which is what you want when a pin is
   wrong, and what breaks multi-worktree work whenever a pin exists at all.

## What each subagent does

- **Find your root**: `git rev-parse --show-toplevel`. Any directory inside the
  worktree resolves, but the toplevel is robust. It must be absolute — a
  relative path is refused, because it could only resolve against the server's
  own stale directory.
- **Start calls** carry `root` every time, and optionally `expected_branch`,
  which refuses the run if the worktree is not on the branch you believe it is
  — the one failure `root` cannot catch.
- **Reads take `run_id` only** (`run_status`, `get_output`, `get_violations`,
  `cancel_run`). They follow the run's own tree, and keep working even after
  the session moves somewhere with no registry. Passing `root` to a read is a
  hard error by design: a read must never be redirected away from the store
  holding its evidence.
- **`get_metrics`** (experimental) is not a run read: it takes `root` like a
  start call. Every worktree of a repository shares its metrics, so any
  worktree's root answers for the repository.
- **Unknown arguments are refused, not ignored** — a misspelled
  `expected_branch` would otherwise silently disarm the guard it was meant to be.

```
start_run({ suite: "tests",
            root: "/repo/.claude/worktrees/feature-a",
            expected_branch: "agent/feature-a" })

run_status({ run_id: "20260818-190412Z-4821-000001" })   # run_id alone
```

## Checking the reply

```jsonc
{
  "run_id": "…",
  "context": {
    "config_root": "/repo/.claude/worktrees/feature-a",
    "root_source": "call",              // ← must be "call"
    "git": { "branch": "agent/feature-a",
             "worktree_root": "/repo/.claude/worktrees/feature-a",
             "dirty": true, "head": "…", "common_dir": "…" }
  },
  "roots": { "outcome": "call", "declared": false }
}
```

If `root_source` comes back `"cwd"`, the root did not arrive and the verdict
describes the launch checkout — discard it. That single assertion is the most
useful check in the whole workflow.

**`binding.matches_record: false` is expected — do not gate on it.**
`run_status` also returns a `binding` block describing where the *server* is
bound right now (the launch checkout). Your run measured your worktree, so the
two differ for every forked subagent, always. `record.context` is the authority
on what was measured. A server launched where no registry resolves has no
binding of its own; there `binding.outcome` reads `"call_bound"` for a run its
own call bound, which is the recommended setup and carries no error.

## Refusals

Nothing runs and nothing is recorded in any tree when a call is refused, so a
refusal is always safe to surface rather than work around. Of the quoted
fragments, `root_mismatch` and `branch_mismatch` are frozen until 1.0 (README,
"Stability"); the others may be reworded.

| Message contains | Cause | Correct response |
|---|---|---|
| `outside this git worktree` | The worktree has no registry of its own; one exists above it | `panoptest init` in the worktree, or commit the registry on the source branch. Never redirect `root` upward |
| `panoptest init` | No registry anywhere above the path | Wrong path, or an unconfigured project |
| `root_mismatch` | Server pinned with `--root` at launch, and your root resolves a different registry (both named) | Remove `--root` from `.mcp.json`; a pin and forked worktrees are incompatible |
| `branch_mismatch` | Right tree, wrong checkout — or detached HEAD, or no git | The worktree is not where you thought; re-read the branch |
| `is relative` | A relative `root` | Pass the absolute path from `git rev-parse --show-toplevel` |
| `not an existing directory` | Stale or invented path | Re-derive it; do not retry with a guess |
| `unknown field` | Misspelled or misplaced argument (e.g. `root` on a read) | The message lists the accepted fields |

## Three properties worth knowing

- **Stores do not collide.** Each worktree keeps its own `.panoptest/`, so
  parallel subagents never contend and retention (20 runs by default) prunes
  per tree. A correctly bound fleet leaves the parent checkout with no run
  store at all — worth asserting in a smoke test.
- **Three verdicts, not two.** `met`, `violated`, `instrument_error`. The third
  means the measurement did not happen (zero tests selected, crash, timeout)
  and must never collapse into pass or fail; `verdict.reason` names which.
- **Output is bounded.** `get_output` and `get_violations` cap at 8192 bytes
  per call and report the true total, so a subagent cannot flood its own
  context. Page deliberately rather than raising caps.

## Paste this into the subagent's prompt or CLAUDE.md

```markdown
## Running tests (you are in your own git worktree)

The panoptest MCP server is shared across this whole session and was launched
in a different checkout. It does not know where you are. Tell it, every time.

Before any test run, get your worktree root:

    git rev-parse --show-toplevel

Pass that absolute path as `root` on every start call:

    start_run({ suite: "<suite>", root: "<worktree root>",
                expected_branch: "<your branch>" })
    start_gate({ gate: "<gate>", root: "<worktree root>",
                 expected_branch: "<your branch>" })

Rules:
- `root` must be absolute. A relative path is refused.
- Reads take run_id ONLY — run_status, get_output, get_violations,
  cancel_run. They follow the run's own tree. Passing `root` to a read
  is an error.
- Unknown arguments are refused, not ignored. Spell them exactly.

Check every start reply before trusting the run:
- `context.root_source` MUST be "call". If it is "cwd", your root did not
  arrive and the verdict is about a different checkout — discard it.
- `context.git.branch` and `context.git.worktree_root` state what was
  measured. They should be yours.
- IGNORE `binding.matches_record: false`. It is expected: `binding`
  describes the server's own binding (the launch checkout), not your run.
  `record.context` is the authority on what was measured.

Verdicts are `met`, `violated`, or `instrument_error`. The third means the
measurement did not happen — never report it as a pass or a failure; read
`verdict.reason` and fix the instrument first.

If a call is refused, the message names the cause verbatim:
- "outside this git worktree" — your worktree has no panoptest.toml of its
  own. Run `panoptest init` here. Do NOT point `root` at the parent
  checkout; that measures someone else's tree.
- "root_mismatch" — the server was pinned with --root at launch and it
  disagrees with your root. Both trees are named. Report it; do not retry.
- "branch_mismatch" — right tree, wrong checkout.
- "is relative" / "not an existing directory" — fix the path you passed.

Nothing runs and nothing is recorded when a call is refused, so a refusal
is always safe to surface rather than work around.
```

## Smoke test before trusting the fleet

- Two worktrees, one server launched at the parent checkout; start a run from
  each with its own `root`.
- Both records show `root_source: "call"` and their own `context.git.branch`.
- `<worktree>/.panoptest/runs/<run_id>/` exists in each worktree, and the
  parent checkout has no `.panoptest/` at all.
- Omit `root` once and confirm the record comes back `root_source: "cwd"` —
  the bug this design prevents, worth having seen.
- Poll with `run_id` alone and confirm the read returns the record regardless
  of where the server thinks it is.
