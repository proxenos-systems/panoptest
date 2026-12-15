#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""The table for scripts/mutants-attribution.py, on real per-mutant logs.

    python3 -I scripts/mutants-attribution-table.py
    cargo run --locked -- run self-attribution-table

Fixtures: tests/fixtures/attribution/ (real captures; see its README).
Standard library only.
"""

import contextlib
import importlib.util
import io
import json
import os
import re
import shlex
import shutil
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.join(HERE, "..", "tests", "fixtures", "attribution")

spec = importlib.util.spec_from_file_location(
    "attribution", os.path.join(HERE, "mutants-attribution.py")
)
attribution = importlib.util.module_from_spec(spec)
spec.loader.exec_module(attribution)

TIMEOUT = "src/metrics.rs:980:43: replace + with - in decode_members"
# Every re-run writes to a fresh scratch directory, never the sweep's own.
OUT = ' --output "$(mktemp -d)"'
TIMING = (
    "src/metrics.rs:400:20: replace match guard deadline "
    ".saturating_duration_since(std::time::Instant::now()) .is_zero() with false in run_bounded"
)
AIMED = "src/metrics.rs:108:5: replace switched_on -> Result<bool, String> with Ok(true)"


def fixture(name):
    with open(os.path.join(FIXTURES, name), errors="replace") as f:
        return f.read()


class Failures(unittest.TestCase):
    def test_a_timeout_kill_is_read_from_the_final_summary(self):
        # A TERMINATING line precedes the Summary; only the list after it counts.
        self.assertEqual(
            attribution.failures(fixture("timeout-kill.log")),
            [("TIMEOUT", "metrics::tests::a_torn_write_costs_only_itself")],
        )

    def test_a_fail_names_its_test(self):
        self.assertEqual(
            attribution.failures(fixture("timing-test-kill.log")),
            [("FAIL", "metrics::tests::a_bounded_query_that_hangs_is_abandoned")],
        )
        self.assertEqual(
            attribution.failures(fixture("aimed-kill.log")),
            [("FAIL", "metrics::tests::resolve_dir_precedence_is_environment_then_registry_then_default")],
        )

    def test_a_cargo_test_failure_names_its_test(self):
        # A sweep run with --test-tool=cargo: libtest's `... FAILED` line and
        # no nextest Summary. Its `... ok` lines and closing `failures:` list
        # add nothing.
        self.assertEqual(
            attribution.failures(fixture("cargo-test-kill.log")),
            [("FAIL", "metrics::tests::resolve_dir_precedence_is_environment_then_registry_then_default")],
        )

    def test_without_a_summary_every_failure_line_counts(self):
        # A nextest log cut off before its Summary (a killed sweep), then a
        # cargo-test log: each runner's failure line counts.
        nextest = fixture("timing-test-kill.log")
        cut = nextest[: attribution.NEXTEST_SUMMARY.search(nextest).start()]
        self.assertEqual(
            attribution.failures(cut + fixture("cargo-test-kill.log")),
            [
                ("FAIL", "metrics::tests::a_bounded_query_that_hangs_is_abandoned"),
                ("FAIL", "metrics::tests::resolve_dir_precedence_is_environment_then_registry_then_default"),
            ],
        )

    def test_colour_codes_are_ignored(self):
        text = "\x1b[1;32m     Summary\x1b[0m [   1.0s] 1 test run\n\x1b[1;31m        FAIL\x1b[0m [   0.1s] (1/1) crate a::b\n"
        self.assertEqual(attribution.failures(text), [("FAIL", "a::b")])


class Timing(unittest.TestCase):
    def test_every_timing_fragment_is_needed(self):
        # Each name is matched by its fragment and by no other, so dropping
        # (or garbling) any one fragment fails here.
        samples = {
            "heartbeat": "a::heartbeat_is_sent",
            "timeout": "a::the_timeout_fires",
            "timed_out": "a::the_read_timed_out",
            "prune": "a::old_runs_are_pruned",
            "poll": "a::poll_until_ready",
            "deadline": "a::a_deadline_passes",
            "clock": "a::wall_clock_moves",
            "skew": "a::skew_is_tolerated",
            "sigint": "a::sigint_is_forwarded",
            "sigterm": "a::sigterm_is_forwarded",
            "signal": "a::a_signal_is_forwarded",
            "_hangs?_": "a::a_query_that_hangs_is_abandoned",
            "sleep": "a::sleep_then_wake",
            "interval": "a::the_interval_elapses",
            # Words that also name deterministic state. Each keeps its place:
            # in a real consumer's suite, tests of these shapes wait on
            # sleeps, deadlines or timeouts, and only the word marks them
            # (2026-11-03: about a third of the tests these five alone name).
            "orphan": "a::an_orphan_is_reaped_within_the_bound",
            "budget": "a::the_unbounded_budget_is_refused",
            "cancel": "a::a_cancel_releases_the_counter",
            "liveness": "a::liveness_counts_received_datagrams",
            "stale": "a::a_stale_entry_is_republished",
        }
        fragments = attribution.DEFAULT_TIMING.split("|")
        self.assertEqual(sorted(fragments), sorted(samples))
        for fragment, test in samples.items():
            self.assertIsNotNone(re.search(fragment, test, re.I), test)
            others = "|".join(f for f in fragments if f != fragment)
            self.assertIsNone(re.search(others, test, re.I), test)


class Rerun(unittest.TestCase):
    def test_the_name_is_escaped_for_rust_regex_and_anchored(self):
        self.assertEqual(
            attribution.rerun_command(TIMEOUT),
            r"cargo mutants --re '^src/metrics\.rs:980:43: replace \+ with \- in decode_members$'" + OUT,
        )

    def test_quotes_survive_the_shell(self):
        self.assertEqual(
            attribution.rerun_command("src/a.rs:1:2: replace f -> &'a str with \"\""),
            "cargo mutants --re '^src/a\\.rs:1:2: replace f \\-> \\&'\"'\"'a str with \"\"$'" + OUT,
        )

    def test_the_sweeps_own_options_are_kept(self):
        # A per-binary parallel sweep's shape: scope options stay, the
        # tool's arguments stay after `--`, and the jobs go.
        argv = ["cargo", "mutants", "-p", "pkg", "--test-tool=nextest", "--jobs", "4", "--", "-E", "binary(x)"]
        self.assertEqual(
            attribution.rerun_command("src/a.rs:1:2: m", argv),
            r"cargo mutants -p pkg --test-tool=nextest --re '^src/a\.rs:1:2: m$'" + OUT + " -- -E 'binary(x)'",
        )

    def test_jobs_diff_name_filters_and_output_are_dropped_in_every_spelling(self):
        # A sweep's own --re would widen the re-run: cargo-mutants ORs them.
        # A shard other than 0 would hold no mutant; --iterate would skip one
        # an earlier re-run caught; the sweep's output directory would have
        # its evidence rotated away. cargo-mutants 27.1.0 accepts each
        # spelling (`--regex` and `--examine-re` are hidden aliases of --re).
        for dropped in (
            ["--jobs", "8"], ["--jobs=8"], ["-j", "8"], ["-j8"],
            ["--in-diff", "d.diff"], ["--in-diff=d.diff"], ["-D", "d.diff"], ["-Dd.diff"],
            ["--re", "x"], ["--re=x"], ["-F", "x"], ["-Fx"],
            ["--regex", "x"], ["--regex=x"], ["--examine-re", "x"], ["--examine-re=x"],
            ["--examine-regex", "x"], ["--examine-regex=x"],
            ["--shard", "1/4"], ["--shard=1/4"], ["--iterate"],
            ["--output", "out"], ["--output=out"], ["-o", "out"], ["-oout"],
            ["--shard", "1/4", "--sharding", "round-robin"],  # --sharding alone is refused
            ["-vF", "x"],  # a short-flag cluster: -v stays, below
        ):
            if dropped[0] == "-vF":
                argv = ["cargo", "mutants", "--file", "f.rs", *dropped, "--test-workspace=true"]
                self.assertEqual(
                    attribution.rerun_command("m", argv),
                    "cargo mutants --file f.rs -v --test-workspace=true --re '^m$'" + OUT,
                )
                continue
            argv = ["cargo", "mutants", "--file", "f.rs", *dropped, "--test-workspace=true"]
            self.assertEqual(
                attribution.rerun_command("m", argv),
                "cargo mutants --file f.rs --test-workspace=true --re '^m$'" + OUT,
                dropped,
            )

    def test_a_tool_argument_after_the_separator_is_never_dropped(self):
        argv = ["cargo", "mutants", "--", "-j", "2", "--re", "y"]
        self.assertEqual(attribution.rerun_command("m", argv), "cargo mutants --re '^m$'" + OUT + " -- -j 2 --re y")

    def test_an_options_value_is_never_read_as_an_option(self):
        # -C and --cargo-test-arg pass their value on to cargo, dashes and all.
        cases = [
            (["-C", "-j2", "--test-tool=nextest"], "-C -j2 --test-tool=nextest --re '^m$'"),
            (["--cargo-test-arg", "--re", "--file", "f.rs"], "--cargo-test-arg --re --file f.rs --re '^m$'"),
            (["--cargo-arg", "--", "-p", "x"], "--cargo-arg -- -p x --re '^m$'"),
            (["--iterate", "--file", "f.rs"], "--file f.rs --re '^m$'"),  # a flag takes no value
            (["-vj8", "-p", "x"], "-v -p x --re '^m$'"),  # a cluster loses only its dropped part
            (["-vV", "-p", "x"], "-vV -p x --re '^m$'"),  # and is left whole when nothing is
            (["-C", "-vF", "-p", "x"], "-C -vF -p x --re '^m$'"),  # a value is never split as a cluster
        ]
        for options, rerun in cases:
            argv = ["cargo", "mutants", *options]
            self.assertEqual(attribution.rerun_command("m", argv), "cargo mutants " + rerun + OUT, options)

    def test_every_valued_short_option_takes_the_rest_of_its_cluster(self):
        # cargo-mutants 27.1.0's valued short options (every letter tried by
        # hand); -h, -v and -V are its only short flags. Unless the letter is
        # known to take a value, `-vfjF` splits into -v -f -j F and loses -j.
        for letter in "defptCEL":
            argv = ["cargo", "mutants", f"-v{letter}jF"]
            self.assertEqual(attribution.rerun_command("m", argv), f"cargo mutants -v{letter}jF --re '^m$'" + OUT, letter)
        for letter in "jFDo":  # dropped, value and all
            argv = ["cargo", "mutants", f"-v{letter}x"]
            self.assertEqual(attribution.rerun_command("m", argv), "cargo mutants -v --re '^m$'" + OUT, letter)


class Main(unittest.TestCase):
    def setUp(self):
        # Laid out as panoptest lays out a run: <run>/artifacts/mutants.out.
        self.root = os.path.realpath(tempfile.mkdtemp(prefix="attribution-table-"))
        self.run = os.path.join(self.root, "runs", "R")
        self.dir = os.path.join(self.run, "artifacts", "mutants.out")
        os.makedirs(os.path.join(self.dir, "log"))

    def tearDown(self):
        shutil.rmtree(self.root)

    def meta(self, argv, cwd=".", env_names=("CARGO_MUTANTS_OUTPUT",), config_root=None):
        """The run's meta.json, with the fields a real schema-1 run records."""
        meta = {
            "schema": 1,
            "target": {"kind": "suite", "name": "s", "argv": argv, "cwd": cwd, "env_names": list(env_names)},
            "context": {"config_root": config_root or self.root},
        }
        with open(os.path.join(self.run, "meta.json"), "w") as f:
            json.dump(meta, f)

    def sweep(self, caught):
        """A mutants.out whose caught mutants are `caught`: (name, fixture)."""
        outcomes = [{"scenario": "Baseline", "summary": "Success"}]
        for i, (name, log) in enumerate(caught):
            path = f"log/{i}.log"
            shutil.copy(os.path.join(FIXTURES, log), os.path.join(self.dir, path))
            outcomes.append(
                {"scenario": {"Mutant": {"name": name}}, "summary": "CaughtMutant", "log_path": path}
            )
        outcomes.append({"scenario": {"Mutant": {"name": "missed"}}, "summary": "MissedMutant"})
        with open(os.path.join(self.dir, "outcomes.json"), "w") as f:
            json.dump({"outcomes": outcomes}, f)

    def run_main(self, *args, cwd=None):
        """(exit code, stdout); stderr lands in self.err."""
        out, err = io.StringIO(), io.StringIO()
        argv, here = sys.argv, os.getcwd()
        sys.argv = ["mutants-attribution.py", self.dir, *args]
        try:
            os.chdir(cwd or self.root)
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = attribution.main()
        finally:
            sys.argv = argv
            os.chdir(here)
        self.err = err.getvalue()
        return code, out.getvalue()

    def all_three(self):
        self.sweep([(TIMEOUT, "timeout-kill.log"), (TIMING, "timing-test-kill.log"), (AIMED, "aimed-kill.log")])

    def test_load_kills_are_flagged_and_an_ordinary_one_is_not(self):
        self.all_three()
        code, out = self.run_main()
        self.assertEqual(code, 1)
        self.assertIn("caught: 3 | flagged: 2\n", out)
        self.assertIn(f"every failure a timeout, signal or timing-sensitive test: {TIMEOUT}\n", out)
        self.assertIn(f"every failure a timeout, signal or timing-sensitive test: {TIMING}\n", out)
        self.assertNotIn(AIMED, out)

    def test_aimed_never_suppresses_a_load_flag(self):
        self.all_three()
        code, out = self.run_main("--aimed", "metrics::tests")
        self.assertEqual(code, 1)
        self.assertIn("caught: 3 | flagged: 2\n", out)
        self.assertNotIn(AIMED, out)

    def test_aimed_flags_a_kill_by_no_aimed_test(self):
        self.sweep([(AIMED, "aimed-kill.log")])
        self.assertEqual(self.run_main("--aimed", "resolve_dir")[0], 0)
        code, out = self.run_main("--aimed", "nothing_matches")
        self.assertEqual(code, 1)
        self.assertIn(f"killed by no aimed test: {AIMED}\n", out)

    def test_nothing_caught_is_nothing_to_attribute(self):
        # A wrong run dir must not read as a clean attribution.
        self.sweep([])  # one missed mutant, none caught
        self.assertEqual(self.run_main(), (2, ""))
        self.assertIn("nothing to attribute: 1 mutant outcome, none caught", self.err)
        with open(os.path.join(self.dir, "outcomes.json"), "w") as f:
            json.dump({"outcomes": [{"scenario": "Baseline", "summary": "Success"}]}, f)
        self.assertEqual(self.run_main(), (2, ""))
        self.assertIn("nothing to attribute: 0 mutant outcomes, none caught", self.err)

    def test_a_panoptest_run_reruns_its_own_command(self):
        self.sweep([(TIMEOUT, "timeout-kill.log")])
        self.meta(["cargo", "mutants", "--in-diff", "d.diff", "--test-tool=nextest", "--jobs", "8"])
        rerun = r"cargo mutants --test-tool=nextest --re '^src/metrics\.rs:980:43: replace \+ with \- in decode_members$'" + OUT
        code, out = self.run_main()
        self.assertEqual(code, 1)
        self.assertIn(f"      re-run alone: {rerun}\n", out)
        self.assertNotIn("scope options", out)
        # Run from elsewhere, it says where to run it.
        out = self.run_main(cwd=self.dir)[1]
        self.assertIn(f"      re-run alone: cd {shlex.quote(self.root)} && {rerun}\n", out)

    def test_a_suite_cwd_is_where_the_rerun_runs(self):
        self.sweep([(TIMEOUT, "timeout-kill.log")])
        os.mkdir(os.path.join(self.root, "sub"))
        self.meta(["cargo", "mutants"], cwd="sub")
        out = self.run_main()[1]
        self.assertIn(f"      re-run alone: cd {shlex.quote(os.path.join(self.root, 'sub'))} && cargo mutants --re ", out)
        self.assertNotIn("cd ", self.run_main(cwd=os.path.join(self.root, "sub"))[1])

    def test_a_suites_own_environment_is_named(self):
        self.sweep([(TIMEOUT, "timeout-kill.log")])
        self.meta(["cargo", "mutants"], env_names=["CARGO_MUTANTS_OUTPUT", "RUSTFLAGS", "TZ"])
        out = self.run_main()[1]
        self.assertIn("  note: the suite also sets RUSTFLAGS, TZ; give each re-run the same values\n", out)
        self.meta(["cargo", "mutants"])  # only panoptest's own output redirection
        self.assertNotIn("note:", self.run_main()[1])

    def test_no_note_when_nothing_is_flagged(self):
        self.sweep([(AIMED, "aimed-kill.log")])
        self.meta(["cargo", "mutants"], env_names=["CARGO_MUTANTS_OUTPUT", "RUSTFLAGS"])
        self.assertEqual(self.run_main(), (0, "caught: 1 | flagged: 0\n"))

    def test_a_symlink_to_the_run_still_reruns_its_own_command(self):
        self.sweep([(TIMEOUT, "timeout-kill.log")])
        self.meta(["cargo", "mutants", "-p", "x"])
        link = os.path.join(self.root, "latest")
        os.symlink(self.dir, link)
        self.dir = link
        self.assertIn("      re-run alone: cargo mutants -p x --re ", self.run_main()[1])

    def test_a_hand_run_sweep_gets_the_placeholder(self):
        placeholder = f"      re-run alone, with the sweep's scope options: {attribution.rerun_command(TIMEOUT)}\n"
        self.sweep([(TIMEOUT, "timeout-kill.log")])
        self.assertIn(placeholder, self.run_main()[1])  # no meta.json
        self.meta(["sh", "-c", "cargo mutants"])  # not a cargo-mutants argv
        self.assertIn(placeholder, self.run_main()[1])
        self.meta(["cargo", "nextest", "run"])  # cargo, but not cargo-mutants
        self.assertIn(placeholder, self.run_main()[1])
        for argv in (["cargo"], {"0": "cargo", "1": "mutants"}):  # too short; not a list
            self.meta(argv)
            self.assertIn(placeholder, self.run_main()[1])
        with open(os.path.join(self.run, "meta.json"), "w") as f:
            f.write("{")  # unreadable
        self.assertIn(placeholder, self.run_main()[1])
        # A mutants.out outside a run's artifacts/ never borrows a meta.json,
        # even with one where artifacts/ would have been.
        self.meta(["cargo", "mutants", "-p", "x"])
        shutil.copy(os.path.join(self.run, "meta.json"), os.path.join(self.root, "runs", "meta.json"))
        moved = os.path.join(self.run, "mutants.out")
        os.rename(self.dir, moved)
        self.dir = moved
        self.assertIn(placeholder, self.run_main()[1])

    def test_a_windows_cargo_is_recognised(self):
        self.sweep([(TIMEOUT, "timeout-kill.log")])
        self.meta(["CARGO.EXE", "mutants", "-p", "x"])  # case-insensitive filesystems
        self.assertIn("      re-run alone: CARGO.EXE mutants -p x --re ", self.run_main()[1])

    def test_a_bad_regex_exits_2(self):
        # A bad option is bad input, never a traceback's exit 1 ("flagged").
        self.all_three()
        for option in ("--aimed", "--timing"):
            self.assertEqual(self.run_main(option, "config::("), (2, ""), option)
            self.assertIn(option, self.err)

    def test_unreadable_input_exits_2(self):
        self.assertEqual(self.run_main()[0], 2)  # no outcomes.json
        self.sweep([(AIMED, "aimed-kill.log")])
        os.remove(os.path.join(self.dir, "log", "0.log"))
        self.assertEqual(self.run_main()[0], 2)  # a log it names is gone
        # Malformed outcomes are bad input, never a traceback's exit 1 ("flagged").
        name_5 = {"scenario": {"Mutant": {"name": 5}}, "summary": "CaughtMutant", "log_path": "log/0.log"}
        shutil.copy(os.path.join(FIXTURES, "aimed-kill.log"), os.path.join(self.dir, "log", "0.log"))
        for outcomes in ({"a": 1}, ["not an outcome"], [name_5]):
            with open(os.path.join(self.dir, "outcomes.json"), "w") as f:
                json.dump({"outcomes": outcomes}, f)
            self.assertEqual(self.run_main()[0], 2, outcomes)


if __name__ == "__main__":
    result = unittest.main(exit=False).result
    # A table that loads no test must not pass: before 3.12, "Ran 0 tests"
    # exits 0, and the suite reading it would say met.
    sys.exit(0 if result.wasSuccessful() and result.testsRun else 1)
