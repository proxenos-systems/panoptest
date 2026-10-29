# MCP reads stop short of the evidence: no paging through a stream, and violations without their failure text

> Status: **fixed** in v0.5.0 (options 1 and 3). Found 2026-10-04 in a
> field run (an agent driving panoptest over MCP in a Linux VM guest).

## What happens

Bounded reads are the point of panoptest's MCP facade, and the bounds
held. What was missing is a way to read *past* them over MCP.
`get_output` returns at most 8 KiB, chosen by `grep`, `head`, or `tail`,
and has no offset. A stream larger than the cap has a head and a tail
the caller can reach, but no middle, except through a regex that happens
to slice it. `get_violations` pages the full list, but each item is only
a name: for a nextest failure, the test's name without its panic
message. So every client that needed the whole of a build log, a list of
missed mutants, or the reason a test failed read the run directory from
disk instead.

## Evidence

Field run, panoptest 0.4.2 at `174f877` (the same tree as `b882f7b`):

- Mutation runs on third-party crates: a stdout of about 18 KB holding
  156 `MISSED` lines (bartib), and 85 missed lines (xsv), of which a
  single `grep` call returned about 82 before the cap. Another client
  read the full missed list "in bounded chunks" from disk. These runs
  were read from stdout only because `get_violations` was empty for them
  ([mutant-timeout-hides-a-complete-reading.md][timeout]).
- A 426-crate workspace onboarding: `get_output` was "too small for
  baseline build logs". For 60 test failures, the agent took
  `run_status`'s 5-item preview to be the limit of what it could read,
  and read the stored `junit.xml` from disk to get all 60 names. It then
  classified each failure's cause, which the names alone don't carry.
- `src/output.rs:27-28`: `MCP_DEFAULT_MAX_BYTES = 4096`,
  `MCP_HARD_CAP_BYTES = 8192`, applied at `src/mcp.rs:1173-1178`.
  `GetOutputRequest` (`src/mcp.rs:234-250`) takes `grep`, `head`, `tail`,
  and `max_bytes`, but no offset, and `head` and `tail` exclude each
  other.
- `get_violations` (`src/mcp.rs:1202-1234`) defaults to 10 items and
  4 KiB and is capped at 50 and 8 KiB (`src/mcp.rs:97-100`). The nextest
  parser keeps only `classname::name` per failed testcase
  (`src/parsers/nextest.rs:218-228`), though the junit node carries a
  `<failure>` message.
- `run_status` inlines at most 5 items and 2 KiB (`src/store.rs:34-35`,
  `bound_preview` at `:550`). The preview is by design, and the record
  carries `violations_total`, but nothing in the reply names
  `get_violations` as the way to the rest.

## Why it matters

The design's promise is "verdict plus violations, full logs on request".
When the request cannot reach the evidence, clients leave the protocol
and parse files whose layout is not a contract. The agent then holds
more unbounded text, not less. The cap protects the client's context.
It should not also decide which parts of the evidence the client can
reach at all.

## Options

Options 1 and 3 were chosen (2026-10-04). Option 2 (a bounded failure
excerpt per nextest violation) is deferred: the junit report, failure
messages included, is now a documented artifact path, readable whole
through the paging `get_output`. The 8 KiB per-call cap is frozen
([kickoff-v0.md][kick]) and stays in every option.

1. **An offset on `get_output`.** A byte or line offset plus
   `next_offset` in the reply, mirroring `get_violations`, so any stream
   can be read whole in capped pages.
2. **Richer violations.** Store a bounded failure excerpt per nextest
   violation (the junit `<failure>` message, truncated), with its own
   per-item byte cap inside the existing page caps.
3. **Point, don't widen.** Keep the reads as they are, but have
   `run_status` name `get_violations` beside a preview shorter than
   `violations_total`, and document the artifact paths (`junit.xml`,
   `mutants.out/*.txt`) readers will otherwise discover by hand.

## Non-goals

- A `root` on reads. That is a recorded non-goal
  ([caller-supplied-binding.md][binding]). One consequence is not
  addressed here: a run this server did not start is found only through
  the launch binding (`read_root`, `src/mcp.rs:776-785`). So after a
  server restart, a call-bound run from a server launched outside any
  registry can't be read over MCP.

[timeout]: mutant-timeout-hides-a-complete-reading.md
[kick]: ../kickoff-v0.md
[binding]: caller-supplied-binding.md
