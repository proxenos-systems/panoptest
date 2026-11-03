#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Which tests killed each caught mutant, from cargo-mutants' per-mutant logs.

A parallel sweep (CARGO_MUTANTS_JOBS > 1) loads the machine, and a loaded
machine can fail a test for reasons unrelated to the mutant, which scores
the mutant caught. This check reads a sweep's `mutants.out` and flags every
caught mutant whose kill load alone could explain:

- every failure was a timeout or a signal (nextest's slow-timeout kills any
  test that runs too long, whatever it is called), or a test whose name
  marks it timing-sensitive (`--timing`) — aimed at the change or not;
- with `--aimed`, no failing test is aimed at the changed code.

It errs toward flagging: cargo-mutants stops a mutant's tests at the first
failure, so a log names only the first tests to fail. For each flagged
mutant it prints a command that re-runs that one mutant alone; the re-run
must report exactly one mutant tested, and caught.

    python3 -I scripts/mutants-attribution.py \\
        .panoptest/runs/<run-id>/artifacts/mutants.out --aimed 'metrics|config::'

Exits 0 when nothing is flagged, 1 when something is, 2 on bad input.
Standard library only.
"""

import argparse
import json
import os
import re
import shlex
import sys

# Tests whose pass or fail can depend on timing: heartbeats, timeouts,
# deadlines, polling, signals. Whole fragments, so `live` in `must_live`
# or `hang` in `changes` does not count.
DEFAULT_TIMING = (
    r"heartbeat|timeout|timed_out|wall_clock|prune|liveness|budget|poll|"
    r"deadline|stale|clock|skew|sigint|sigterm|signal|orphan|cancel|_hangs?_|"
    r"sleep|interval"
)
# A failure status that load alone can produce, whatever the test.
LOAD_STATUSES = re.compile(r"TIMEOUT|TERMINATING|SIG[A-Z]+")

ANSI = re.compile(r"\x1b\[[0-9;]*m")
# nextest, after its `Summary` line, lists each failure:
#     TIMEOUT [  10.014s] (286/288) panoptest metrics::tests::a_torn_write
NEXTEST_FAILURE = re.compile(
    r"^\s*(FAIL|TIMEOUT|SIG[A-Z]+|LEAK-FAIL|TERMINATING)\s+\[[^\]]*\]\s+"
    r"(?:\([^)]*\)\s+)?\S+\s+(\S+)\s*$",
    re.M,
)
NEXTEST_SUMMARY = re.compile(r"^\s*Summary \[", re.M)
# cargo test: `test metrics::tests::x ... FAILED`
CARGO_FAILURE = re.compile(r"^test (\S+) \.\.\. FAILED", re.M)


def failures(log_text):
    """(status, test) pairs from one mutant's log: nextest's final failure
    list when there is one (nested output a failing test printed comes
    before it), else every nextest or cargo-test failure line."""
    text = ANSI.sub("", log_text)
    summaries = list(NEXTEST_SUMMARY.finditer(text))
    if summaries:
        tail = text[summaries[-1].end():]
        return sorted(set(NEXTEST_FAILURE.findall(tail)))
    found = set(NEXTEST_FAILURE.findall(text))
    found |= {("FAIL", test) for test in CARGO_FAILURE.findall(text)}
    return sorted(found)


# The characters Rust's `regex::escape` escapes — what cargo-mutants'
# `--re` parses. (Python's `re.escape` also escapes spaces, which Rust's
# regex need not accept.)
RUST_REGEX_META = set("\\.+*?()|[]{}^$#&-~")


def rerun_command(name):
    escaped = "".join("\\" + c if c in RUST_REGEX_META else c for c in name)
    return "cargo mutants --re " + shlex.quote("^" + escaped + "$")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("mutants_out", help="a sweep's mutants.out directory")
    parser.add_argument("--aimed", help="regex naming the tests aimed at the changed code")
    parser.add_argument("--timing", default=DEFAULT_TIMING, help="regex naming timing-sensitive tests")
    args = parser.parse_args()
    timing = re.compile(args.timing, re.I)
    aimed = re.compile(args.aimed, re.I) if args.aimed else None

    try:
        with open(os.path.join(args.mutants_out, "outcomes.json")) as f:
            outcomes = json.load(f)["outcomes"]
        caught = []
        for outcome in outcomes:
            if outcome.get("summary") != "CaughtMutant":
                continue
            name = outcome["scenario"]["Mutant"]["name"]
            with open(os.path.join(args.mutants_out, outcome["log_path"]), errors="replace") as f:
                caught.append((name, failures(f.read())))
    except (OSError, ValueError, KeyError, TypeError) as e:
        print(f"cannot read {args.mutants_out}: {e!r}", file=sys.stderr)
        return 2

    flagged = []
    for name, found in caught:
        tests = [test for _, test in found]
        load_only = bool(found) and all(
            LOAD_STATUSES.fullmatch(status) or timing.search(test) for status, test in found
        )
        if not found:
            flagged.append((name, "no failing test named in its log", found))
        elif load_only:
            flagged.append((name, "every failure a timeout, signal or timing-sensitive test", found))
        elif aimed and not any(aimed.search(test) for test in tests):
            flagged.append((name, "killed by no aimed test", found))

    print(f"caught: {len(caught)} | flagged: {len(flagged)}")
    for name, why, found in flagged:
        print(f"  {why}: {name}")
        for status, test in found[:5]:
            print(f"      {status} {test}")
        print(f"      re-run alone: {rerun_command(name)}")
    return 1 if flagged else 0


if __name__ == "__main__":
    sys.exit(main())
