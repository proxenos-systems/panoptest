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
must report exactly one mutant tested, and caught. Given a panoptest run's
`artifacts/mutants.out`, that command is the run's own (from its
`meta.json`), less `--jobs`, `--in-diff`, `--shard`, `--sharding`,
`--iterate` and any `--re`; for a sweep run by hand it is a bare
`cargo mutants --re`, to which the sweep's scope options must be added. A
repo whose `.cargo/mutants.toml` sets `examine_re` widens every re-run
(cargo-mutants ORs it with `--re`); the exactly-one check catches that.

    python3 -I scripts/mutants-attribution.py \\
        .panoptest/runs/<run-id>/artifacts/mutants.out --aimed 'metrics|config::'

Exits 0 when nothing is flagged, 1 when something is, and 2 when there is
nothing to attribute (no caught mutant: a wrong directory reads like a
clean check otherwise), the input is unreadable or a regex given to an
option does not compile; stderr says which.
Standard library only.
"""

import argparse
import json
import os
import re
import shlex
import sys

# Tests whose pass or fail can depend on timing: heartbeats, timeouts,
# deadlines, polling, signals, hangs. Each fragment matches anywhere in the
# test's full path, module names included (`poll` also matches `polling`).
# The list errs toward flagging, as the check does: orphan, budget, cancel,
# liveness and stale also name deterministic state, but a false flag costs
# one re-run where a miss lets a load kill count (measured on a large
# consumer's suite, 2026-11-03: about a third of the tests those five words
# alone name wait on sleeps, deadlines or timeouts). `--timing` replaces
# the list.
DEFAULT_TIMING = (
    r"heartbeat|timeout|timed_out|prune|liveness|budget|poll|deadline|stale|"
    r"clock|skew|sigint|sigterm|signal|orphan|cancel|_hangs?_|sleep|interval"
)
# A failure status that load alone can produce, whatever the test. These
# always flag, whatever --timing says.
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


# cargo-mutants 27.1.0's options that take a value (`cargo mutants --help`,
# plus the hidden aliases --regex, --examine-re and --examine-regex of --re,
# and --exclude-regex of --exclude-re; less the unstable --Zmutate-file and
# the --copy_git alias, whose values cannot start with `-` and so stay put
# either way). The token after one is its value, whatever it looks like:
# `-C -j2` passes -j2 to cargo.
VALUED = {
    "--cap-lints", "--profile", "--config", "--copy-target", "--copy-vcs",
    "--gitignore", "-L", "--level", "--baseline", "--build-timeout-multiplier",
    "--build-timeout", "-C", "--cargo-arg", "--cargo-test-arg", "-j", "--jobs",
    "--jobserver", "--jobserver-tasks", "--minimum-test-timeout", "--shard",
    "-t", "--timeout", "--timeout-multiplier", "--test-tool", "--sharding",
    "--features", "-F", "--re", "--regex", "--examine-re", "--examine-regex",
    "-e", "--exclude", "-E", "--exclude-re", "--exclude-regex", "-f", "--file", "-D", "--in-diff", "-p", "--package",
    "--skip-calls", "--skip-calls-defaults", "--error", "-d", "--dir",
    "--manifest-path", "--completions", "--annotations", "--colors",
    "--line-col", "-o", "--output", "--test-package", "--test-workspace",
    "--emit-schema",
}
# Options a one-mutant re-run drops: the parallelism; the diff filter (the
# diff may be gone); the sweep's own name filters (cargo-mutants ORs every
# --re, so one would widen the re-run); a shard (the one mutant lands in
# shard 0) and its --sharding (refused without --shard); --iterate (it
# would skip a mutant an earlier re-run caught); and the output directory
# (a re-run there would rotate the sweep's own evidence away), replaced by
# a fresh scratch one (RERUN_OUTPUT).
DROPPED = {
    "-j", "--jobs", "-D", "--in-diff", "-F", "--re", "--regex", "--examine-re",
    "--examine-regex", "--shard", "--sharding", "--iterate", "-o", "--output",
}
RERUN_OUTPUT = '--output "$(mktemp -d)"'


def option_name(arg):
    """(the option `arg` names, whether its value is attached), or (None,
    False) for a non-option: `--jobs=8` -> ("--jobs", True), `-j8` -> ("-j",
    True)."""
    if arg.startswith("--") and len(arg) > 2:
        name, eq, _ = arg.partition("=")
        return name, bool(eq)
    if arg.startswith("-") and len(arg) > 1 and arg != "--":
        return arg[:2], len(arg) > 2
    return None, False


def short_options(arg):
    """A short-option cluster split into its options: `-vF` -> ["-v", "-F"],
    `-vj8` -> ["-v", "-j8"] (a valued option takes the rest as its value)."""
    parts = []
    for k in range(1, len(arg)):
        parts.append("-" + arg[k])
        if parts[-1] in VALUED:
            parts[-1] += arg[k + 1:]
            break
    return parts


def rerun_command(name, argv=None):
    """A shell command that re-runs mutant `name` alone: `argv` (a sweep's
    `cargo mutants ...`) less DROPPED, plus an escaped and anchored --re and
    RERUN_OUTPUT before the test tool's own arguments; without `argv`, a
    bare `cargo mutants --re`."""
    escaped = "".join("\\" + c if c in RUST_REGEX_META else c for c in name)
    argv = argv or ["cargo", "mutants"]
    kept, i = [], 0
    while i < len(argv) and argv[i] != "--":
        arg = argv[i]
        i += 1
        cluster = arg.startswith("-") and not arg.startswith("--") and len(arg) > 2
        parts = short_options(arg) if cluster else [arg]
        values, out = [], []
        for part in parts:
            option, attached = option_name(part)
            value = argv[i:i + 1] if option in VALUED and not attached else []
            i += len(value)
            values += value
            if option not in DROPPED:
                out += [part] + value
        # A cluster stays whole unless one of its options was dropped.
        kept += [arg] + values if len(out) == len(parts) + len(values) else out
    tool_args = " " + shlex.join(argv[i:]) if argv[i:] else ""
    return shlex.join(kept + ["--re", "^" + escaped + "$"]) + " " + RERUN_OUTPUT + tool_args


def sweep_command(mutants_out):
    """(argv, directory, extra env names) of the panoptest run whose
    `artifacts/` holds `mutants_out`, or None (a sweep run by hand, or a
    run that is not a `cargo mutants` argv)."""
    artifacts = os.path.dirname(os.path.realpath(mutants_out))
    if os.path.basename(artifacts) != "artifacts":
        return None
    try:
        with open(os.path.join(os.path.dirname(artifacts), "meta.json")) as f:
            meta = json.load(f)
        target = meta["target"]
        argv = target["argv"]
        directory = os.path.normpath(os.path.join(meta["context"]["config_root"], target.get("cwd", ".")))
        # panoptest sets CARGO_MUTANTS_OUTPUT itself; a re-run should not.
        env = [n for n in target.get("env_names", []) if n != "CARGO_MUTANTS_OUTPUT"]
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return None
    if not (isinstance(argv, list) and all(isinstance(a, str) for a in argv)):
        return None
    if len(argv) < 2 or os.path.basename(argv[0]).lower() not in ("cargo", "cargo.exe") or argv[1] != "mutants":
        return None
    return argv, directory, env


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("mutants_out", help="a sweep's mutants.out directory")
    parser.add_argument("--aimed", help="regex naming the tests aimed at the changed code")
    parser.add_argument("--timing", default=DEFAULT_TIMING, help="regex naming timing-sensitive tests")
    args = parser.parse_args()
    try:
        timing = re.compile(args.timing, re.I)
    except re.error as e:
        print(f"bad --timing regex: {e}", file=sys.stderr)
        return 2
    try:
        aimed = re.compile(args.aimed, re.I) if args.aimed else None
    except re.error as e:
        print(f"bad --aimed regex: {e}", file=sys.stderr)
        return 2

    try:
        with open(os.path.join(args.mutants_out, "outcomes.json")) as f:
            outcomes = json.load(f)["outcomes"]
        caught = []
        mutants = 0
        for outcome in outcomes:
            mutants += isinstance(outcome.get("scenario"), dict)
            if outcome.get("summary") != "CaughtMutant":
                continue
            name = outcome["scenario"]["Mutant"]["name"]
            if not isinstance(name, str):
                raise TypeError(f"mutant name {name!r} is not a string")
            with open(os.path.join(args.mutants_out, outcome["log_path"]), errors="replace") as f:
                caught.append((name, failures(f.read())))
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as e:
        print(f"cannot read {args.mutants_out}: {e!r}", file=sys.stderr)
        return 2
    if not caught:
        plural = "" if mutants == 1 else "s"
        print(f"nothing to attribute: {mutants} mutant outcome{plural}, none caught", file=sys.stderr)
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
    sweep = sweep_command(args.mutants_out)
    if flagged and sweep and sweep[2]:
        print(f"  note: the suite also sets {', '.join(sweep[2])}; give each re-run the same values")
    for name, why, found in flagged:
        print(f"  {why}: {name}")
        for status, test in found[:5]:
            print(f"      {status} {test}")
        if sweep:
            argv, directory, _ = sweep
            here = os.path.realpath(directory) == os.path.realpath(os.getcwd())
            cd = "" if here else f"cd {shlex.quote(directory)} && "
            print(f"      re-run alone: {cd}{rerun_command(name, argv)}")
        else:
            print(f"      re-run alone, with the sweep's scope options: {rerun_command(name)}")
    return 1 if flagged else 0


if __name__ == "__main__":
    sys.exit(main())
