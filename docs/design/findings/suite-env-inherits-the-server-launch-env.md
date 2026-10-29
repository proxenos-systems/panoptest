# A suite's environment is whatever the MCP server was launched with, and nothing says so

> Status: **fixed** in v0.5.0 (option 3). Found 2026-10-04 in a field
> run (an agent driving panoptest over MCP in a Linux VM guest). This is
> a documentation finding: the behaviour is the frozen one, but a reader
> can't tell what it is.

## What happens

A suite's `env` table is merged over the environment the panoptest
process inherited. Under MCP, that chain is: the client launches
`panoptest mcp` with some environment, the server spawns the CLI with
that environment unchanged, and the CLI spawns the tool with it plus the
suite's `env`. So a suite run sees the environment the *client* chose to
give the server, as it was when the server started. That is often not
the environment of the agent's own shell. Clients commonly filter what
they hand a stdio server. And anything the agent adds to its shell's
`PATH` later in the session, such as a tool it installed, never reaches
the server.

## Evidence

- One client agent reported: "suite env is additive over a minimal
  runner environment, so `PATH` had to be set explicitly or
  cargo/nextest/mutants were not found." The minimal environment was not
  panoptest's. The client passes a stdio MCP server only `PATH`, `HOME`,
  `USER`, `LANG`, `LC_ALL`, `TERM`, `SHELL`, `TMPDIR`, and `XDG_*`, taken
  from its own launch. The field record doesn't show whether the missing
  directories were absent from that launch `PATH` or were added during
  the session, where the agent installed seven tools of its own. Either
  way, the cause is upstream of panoptest. The same filter dropped the
  proxy variables, so cargo inside a run had no route out until the
  client's config passed them through.
- `src/runner.rs:163-170` builds the tool's `Command` with
  `.envs(&spec.env)` and no `env_clear`, so it inherits.
  `src/mcp.rs:801-821` spawns the CLI with no environment changes.
  `env_clear` appears nowhere in `src/`.
- The frozen registry sketch says it in one comment:
  `env = { ... }   # optional, merged over inherited env`
  (`docs/kickoff-v0.md:295` when this was written, now
  `docs/design/kickoff-v0.md`). The README does not mention suite `env`.
- A run records env-override *names* only (by design: values can be
  secrets). A `spawn_failed` for `cargo` says
  ``cannot spawn `cargo`: …`` (`src/runner.rs:41-42`) but not which
  `PATH` was searched.

## Why it matters

The fix the agent reached for was hard-coding `PATH` into
`panoptest.toml`, a file that is committed and shared. That bakes one
machine's layout into the registry, to make up for a property of one
client's launch. The real cause was never visible to the agent.

## Options

Option 3 was chosen (2026-10-04): the README paragraph, and the searched
`PATH` named on `spawn_failed`. The resolved `argv[0]` path was not
recorded (see the v0.5 amendment).

1. **Document it.** Add a README paragraph under MCP setup: suites
   inherit the server's launch environment, clients may filter it, and
   the fix is the client's MCP-server `env` config, not the registry.
2. **Make it visible.** Record the resolved path of `argv[0]` in
   `meta.json` (a path, not a secret), and on `spawn_failed`, name the
   `PATH` that was searched.
3. **Both.**

## Non-goals

- Clearing the environment, or adopting the agent's shell environment.
  Merging over the inherited environment is the frozen contract, and
  panoptest has no channel for learning the caller's shell environment.
