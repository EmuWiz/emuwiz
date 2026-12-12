#!/usr/bin/env python3
"""Tests for scripts/ci_test_run_complete.py."""
import unittest
from pathlib import Path

from ci_test_run_complete import incomplete

ROOT = Path(__file__).resolve().parents[1]
GUI = "\x1b[1m\x1b[92m     Running\x1b[0m unittests src/main.rs (target/debug/deps/gui-1)"
CORE = "     Running unittests src/lib.rs (target/debug/deps/core-1)"


def result(passed, failed=0, ignored=0):
    word = "FAILED" if failed else "ok"
    return (f"test result: {word}. {passed} passed; {failed} failed; {ignored} ignored; "
            "0 measured; 5 filtered out; finished in 1.00s")


class CompleteTests(unittest.TestCase):
    def test_finished_programs_pass(self):
        log = [GUI, "running 3 tests", "test a ... ok", result(2, ignored=1),
               CORE, "running 0 tests", result(0), "   Doc-tests core", "running 1 test", result(1)]
        self.assertEqual(incomplete(log), (3, []))

    def test_a_program_that_ends_early_is_named(self):
        log = [GUI, "running 3153 tests", "test a ... ok", "test b ... FAILED",
               CORE, "running 1 test", result(1)]
        self.assertEqual(incomplete(log),
                         (2, [("src/main.rs (target/debug/deps/gui-1)", 3153)]))

    def test_a_nested_result_does_not_stand_in_for_the_program(self):
        log = [GUI, "running 40 tests", "running 1 test", result(1), "test a ... ok"]
        self.assertEqual(incomplete(log)[1][0][1], 40)

    def test_a_program_that_never_announces_its_tests_is_incomplete(self):
        self.assertEqual(incomplete([GUI])[1][0][1], None)

    def test_the_shard_step_checks_its_own_log(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        step = workflow.split("- name: Run tests selected for the change", 1)[1].split("- name:", 1)[0]
        self.assertIn("set -o pipefail", step)
        self.assertIn('--no-fail-fast -- "${selection[@]}" 2>&1 | tee "$log"', step)
        self.assertIn('python3 -I scripts/ci_test_run_complete.py "$log"', step)


if __name__ == "__main__":
    unittest.main()
