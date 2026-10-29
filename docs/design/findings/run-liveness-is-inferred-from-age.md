# A run's liveness is inferred from its age, so a long live run reads "interrupted" and becomes prunable after an hour

> Status: **fixed** in v0.5.0 (option 2). Found 2026-10-04 in a field
> run (an agent driving panoptest over MCP in a Linux VM guest).

## What happens

A reader that did not spawn the run (the CLI, a second MCP server, or
the same server after a restart) classifies a record with no finish
stamp by age alone. Under an hour old, it is `running`. Over an hour, it
is `interrupted`, with a synthetic `instrument_error` verdict. The rule
is the [frozen run-store contract][store], and it is honest in one
direction: a dead run is never a pass. But it knows nothing about the
process. A run whose tool died reads `running` for up to an hour. A run
still alive after an hour reads `interrupted`. The same clock decides
pruning, so after an hour a live run's directory can be deleted under
it.

## Evidence

- The VM running a mutation run on a third-party crate (toon-rust) was
  stopped from outside, at 287 of 1,938 mutants. The run directory kept
  `meta.json` and `tool.pid` with no verdict. `panoptest runs` reads such
  a run as `running` for its first hour and as
  `INSTRUMENT ERROR (interrupted)` after that (panoptest 0.4.2 at
  `174f877`, the same tree as `b882f7b`).
- The suites in that run declared `timeout = "8h"`. Mutation runs there
  took up to 136 minutes. Nothing relates a suite's `timeout` to the
  grace window (`parse_timeout`, `src/config.rs:437`).
- `LIVE_GRACE_SECS = 3600` (`src/store.rs:26`). `RunRecord::state`
  (`src/store.rs:157-165`) is the age test. It is used by `panoptest runs`
  (`src/cli.rs:317`), by `panoptest show` (`src/cli.rs:651`), and by MCP
  `run_status` for any run the server did not spawn
  (`Observed::Foreign`, `src/mcp.rs:1124`). A run the server spawned is
  observed exactly (`src/mcp.rs:1119-1123`).
- `Store::prune` treats any record that is not `Running` as prunable
  (`src/store.rs:524`), and runs at the start of every root run
  (`src/cli.rs:408`, `:522`). A live run older than an hour, outside the
  newest `retention.runs`, is deleted with `remove_dir_all`
  (`src/store.rs:544`). This is a reading of the code. The field run did
  not reach that state.
- `tool.pid` is written at spawn (`src/runner.rs:186-187`) but is read
  only by `cancel_run`, never for liveness.
- Measured 2026-10-04 while fixing this, on a VM guest whose clock was
  set 300 s behind its host: the shared filesystem stamped every mtime
  with the host's clock — a new file, a rewrite of an existing one, and
  `touch` alike — not with the writer's. A heartbeat's mtime is therefore
  on the filesystem's clock, and comparing it with a reader's wall clock
  is wrong by the skew; about 285 s of skew after a host sleep has been
  seen in the field. The fix reads "now" from the same clock (a probe
  file the reader rewrites) rather than assuming the clocks agree.

## Why it matters

Mutation suites are exactly the runs that last for hours, and they are
the ones a second reader polls: another agent, a CLI in another
terminal, or a server that reconnected. Such a reader is told the run
failed while it is still producing evidence. Once its directory is
pruned, the run's eventual verdict has nowhere to land.

## Options

Option 2 was chosen (2026-10-04): under option 1 a killed eight-hour
mutation run would read running, and keep its directory from pruning,
for eight hours. Each one amends the frozen run-store section. Liveness
is judged by the store filesystem's clock, read from a probe file each
judging call rewrites, because that clock — not the writer's or the
reader's — stamps the heartbeat's mtime. And `prune` deletes on a
heartbeat only after seeing it stale and unchanged twice, a full stale
window apart, which no clock skew can fake for a supervisor that is
still beating.

1. **Grace from the run's own cap.** Record the suite's `timeout` in
   `meta.json`, and presume the run live until `started + timeout +
   slack`, keeping one hour as the fallback for suites with no cap.
   This needs no process inspection, but a dead capped run reads
   `running` for longer.
2. **A heartbeat.** The supervising CLI touches a file in the run
   directory every N seconds, and liveness is how recent the heartbeat
   is. This works when the store is read from another host or another
   PID namespace (a VM guest's store read from the host), where a pid
   means nothing.
3. **Pid plus boot identity.** Record the host's boot id beside
   `tool.pid`. A reader on the same boot checks the process, and any
   other reader falls back to age. This is exact locally, but
   PID-recycling and namespace caveats remain.

[store]: ../kickoff-v0.md
