#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Which tests killed each caught mutant, from cargo-mutants' per-mutant logs.

A parallel sweep (CARGO_MUTANTS_JOBS > 1) loads the machine, and a loaded
machine can fail a timing-sensitive test for reasons unrelated to the
mutant, which scores the mutant caught. This check reads a sweep's
`mutants.out` and flags every caught mutant whose failing tests could have
been load alone:

- killed only by timing-sensitive tests (`--timing`), none of them aimed at
  the changed code;
- with `--aimed`, killed by no test aimed at the changed code.

It errs toward flagging: cargo-mutants stops a mutant's test run at the
first failure, so a log names only the first tests to fail. A flagged
mutant is re-run alone (`cargo mutants --re '<name>'`, no jobs override) or
given a test aimed at it.

    python3 -I scripts/mutants-attribution.py \\
        .panoptest/runs/<run-id>/artifacts/mutants.out --aimed 'metrics|config::'

Exits 0 when nothing is flagged, 1 when something is, 2 on bad input.
Standard library only.
"""

import argparse
import json
import os
import re
import sys

# Tests whose pass or fail can depend on timing: heartbeats, timeouts,
# deadlines, polling, signals. Whole fragments, so `live` in `must_live`
# or `hang` in `changes` does not count.
DEFAULT_TIMING = (
    r"heartbeat|timeout|timed_out|wall_clock|prune|liveness|budget|poll|"
    r"deadline|stale|clock|skew|sigint|sigterm|signal|orphan|cancel|_hangs?_|"
    r"sleep|interval"
)

ANSI = re.compile(r"\x1b\[[0-9;]*m")
# nextest: `        FAIL [   0.011s] (  3/288) panoptest metrics::tests::x`
NEXTEST_FAIL = re.compile(
    r"^\s*(?:FAIL|TIMEOUT|SIGSEGV|SIGABRT|SIGKILL|LEAK-FAIL)\s+\[[^\]]*\]\s+"
    r"(?:\(\s*\d+/\d+\)\s+)?\S+\s+(\S+)",
    re.M,
)
# cargo test: `test metrics::tests::x ... FAILED`
CARGO_FAIL = re.compile(r"^test (\S+) \.\.\. FAILED", re.M)


def failing_tests(log_text):
    text = ANSI.sub("", log_text)
    return sorted(set(NEXTEST_FAIL.findall(text)) | set(CARGO_FAIL.findall(text)))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("mutants_out", help="a sweep's mutants.out directory")
    parser.add_argument("--aimed", help="regex naming the tests aimed at the changed code")
    parser.add_argument("--timing", default=DEFAULT_TIMING, help="regex naming timing-sensitive tests")
    args = parser.parse_args()
    try:
        with open(os.path.join(args.mutants_out, "outcomes.json")) as f:
            outcomes = json.load(f)["outcomes"]
    except (OSError, ValueError, KeyError) as e:
        print(f"cannot read outcomes.json in {args.mutants_out}: {e}", file=sys.stderr)
        return 2
    timing = re.compile(args.timing, re.I)
    aimed = re.compile(args.aimed, re.I) if args.aimed else None

    caught = 0
    flagged = []
    for outcome in outcomes:
        if outcome.get("summary") != "CaughtMutant":
            continue
        caught += 1
        name = outcome["scenario"]["Mutant"]["name"]
        with open(os.path.join(args.mutants_out, outcome["log_path"]), errors="replace") as f:
            tests = failing_tests(f.read())
        is_aimed = bool(aimed) and any(aimed.search(t) for t in tests)
        if not tests:
            flagged.append((name, "no failing test named in its log", tests))
        elif all(timing.search(t) for t in tests) and not is_aimed:
            flagged.append((name, "killed only by timing-sensitive tests", tests))
        elif aimed and not is_aimed:
            flagged.append((name, "killed by no aimed test", tests))

    print(f"caught: {caught} | flagged: {len(flagged)}")
    for name, why, tests in flagged:
        print(f"  {why}: {name}")
        for test in tests[:5]:
            print(f"      {test}")
    return 1 if flagged else 0


if __name__ == "__main__":
    sys.exit(main())
