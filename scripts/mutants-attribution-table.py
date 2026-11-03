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

    def test_without_a_summary_every_failure_line_counts(self):
        text = "test a::b ... FAILED\ntest a::c ... ok\n        FAIL [   0.1s] (1/2) crate a::d\n"
        self.assertEqual(attribution.failures(text), [("FAIL", "a::b"), ("FAIL", "a::d")])

    def test_colour_codes_are_ignored(self):
        text = "\x1b[1;32m     Summary\x1b[0m [   1.0s] 1 test run\n\x1b[1;31m        FAIL\x1b[0m [   0.1s] (1/1) crate a::b\n"
        self.assertEqual(attribution.failures(text), [("FAIL", "a::b")])


class Rerun(unittest.TestCase):
    def test_the_name_is_escaped_for_rust_regex_and_anchored(self):
        self.assertEqual(
            attribution.rerun_command(TIMEOUT),
            r"cargo mutants --re '^src/metrics\.rs:980:43: replace \+ with \- in decode_members$'",
        )

    def test_quotes_survive_the_shell(self):
        self.assertEqual(
            attribution.rerun_command("src/a.rs:1:2: replace f -> &'a str with \"\""),
            "cargo mutants --re '^src/a\\.rs:1:2: replace f \\-> \\&'\"'\"'a str with \"\"$'",
        )


class Main(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="attribution-table-")
        os.mkdir(os.path.join(self.dir, "log"))

    def tearDown(self):
        shutil.rmtree(self.dir)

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

    def run_main(self, *args):
        out = io.StringIO()
        argv = sys.argv
        sys.argv = ["mutants-attribution.py", self.dir, *args]
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
                code = attribution.main()
        finally:
            sys.argv = argv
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

    def test_nothing_caught_is_nothing_flagged(self):
        self.sweep([])
        self.assertEqual(self.run_main(), (0, "caught: 0 | flagged: 0\n"))

    def test_unreadable_input_exits_2(self):
        self.assertEqual(self.run_main()[0], 2)  # no outcomes.json
        self.sweep([(AIMED, "aimed-kill.log")])
        os.remove(os.path.join(self.dir, "log", "0.log"))
        self.assertEqual(self.run_main()[0], 2)  # a log it names is gone


if __name__ == "__main__":
    unittest.main()
