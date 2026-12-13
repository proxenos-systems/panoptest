# Design records

These are dated design records, not user documentation. Each was written
at the time it names and is kept as the reasoning behind a decision, so
some of what they describe has since changed. For how to use panoptest, read
the [README](../../README.md) and [docs/forked-subagents.md](../forked-subagents.md).

- [kickoff-v0.md](kickoff-v0.md) — the original v0 design, written at repo
  bootstrap on 2026-08-16. Sections marked **FROZEN** were the first
  contract; the dated amendment sections at the top (v0.2 onward) supersede
  conflicting text below them. Where it disagrees with the README or the
  [CHANGELOG](../../CHANGELOG.md), the newest dated text wins.
- [metrics-ledger.md](metrics-ledger.md) — the metrics ledger (2026-11-03):
  what "has panoptest helped?" counts and refuses to count, the tree
  fingerprint, storage, and the measurements behind them.
- [assess.md](assess.md) — `panoptest assess` (accepted 2026-12-13): a
  per-file account of what a mutation suite's sweeps caught, how fresh
  that is, and what a sweep would cost.
- [findings/](findings/) — one file per finding: what happened, the
  evidence, why it matters, and the options weighed. Each says at the top
  whether it was fixed or adopted, in which release, and which option was
  chosen. All but one (`caller-supplied-binding.md`, a proposal from August
  2026) come from a field run in October 2026 in which agents drove
  panoptest over MCP against a few dozen third-party repositories.

Line numbers and commit hashes in these records point at the code as it
was when they were written. They are not updated as the code moves.
