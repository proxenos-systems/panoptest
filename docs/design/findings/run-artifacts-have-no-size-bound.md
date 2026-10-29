# A single run can write an unbounded amount of disk, and retention counts runs, not bytes

> Status: **fixed** in v0.5.0 (option 1, off by default). Found
> 2026-10-04 in a field run (an agent driving panoptest over MCP in a
> Linux VM guest).

## What happens

panoptest stores bounded *reads* of what a run produced, but puts no
bound on what a run *writes*. The tool's stdout and stderr go straight to
`stdout.log` and `stderr.log`. For mutation suites, panoptest points
`CARGO_MUTANTS_OUTPUT` into the run's `artifacts/`, so cargo-mutants'
per-mutant logs land in the store too. A mutant that turns a loop into
an infinite one, in code that prints, produces a log that grows until
cargo-mutants' per-mutant timeout kills the test.

## Evidence

- A mutation run on a third-party crate (purrcrypt; 403 mutants,
  32 min, panoptest 0.4.2 at `174f877`, the same tree as `b882f7b`) left
  a run directory of about 20 GB. Six mutants of loop counters in
  `src/cipher/mod.rs` (for example `i += 1` → `i *= 1`) made the encoder
  loop forever while its tests printed debug lines. nextest emitted the
  captured output when the timeout's SIGTERM ended each test. Each
  mutant's log under `artifacts/mutants.out/log/` reached 1.3–5.4 GB. The
  largest was 5,447,024,624 bytes, almost all of it one repeated
  `DEBUG ENCODE` triplet.
- `src/runner.rs:158-161` creates the two log files, and `:168-170` hands
  them directly to the child as its stdio. Nothing between the tool and the
  file counts bytes.
- `src/parsers/mutants.rs:28-35` redirects cargo-mutants' output
  directory into `<run_dir>/artifacts`.
- `Store::prune` (`src/store.rs:503-547`) keeps the newest
  `retention.runs` root runs (default 20, `src/config.rs:19`) and deletes
  the rest. It never looks at size, so 20 retained runs of this shape
  would hold 400 GB.

## Why it matters

The run store lives inside the repository being measured (`.panoptest/`)
and usually shares its disk. A full disk mid-run can turn into another
run's `tool_error`, or into a failure of something else on the host
entirely, far from the cause. The verdict of the run that did it was
honest. The damage was to everything beside it. The trigger is ordinary:
loop mutants are routine in cargo-mutants, and printing tests are common
in third-party crates.

## Options

Option 1 was chosen (2026-10-04), opt-in with no default value, the
reason named `artifact_budget_exceeded`. Size-aware retention was not
added.

1. **A per-run byte budget enforced by the runner.** Sample the run
   directory's size during the run. When the budget is exceeded, kill
   the tool's process group and record `instrument_error` with a new
   reason (reason strings are contract, so this is an additive
   amendment). The budget would be a suite or registry setting, with a
   default.
2. **Cap only what panoptest owns, and trim afterwards.** Pipe stdio
   through the runner, keeping the head and tail of each stream beyond a
   cap. After a mutants run, truncate each per-mutant log to its head and
   tail. This does not prevent a full disk while the run is still going.
3. **Size-aware retention plus documentation.** Prune by total bytes as
   well as by count, and document that a mutation suite can need many
   gigabytes per run. The cheapest option, and the weakest.

## Non-goals

- Capping cargo-mutants itself, or changing which tests a mutant runs.
  The looping mutant is a real finding about the crate. The problem is
  only where its output goes.
