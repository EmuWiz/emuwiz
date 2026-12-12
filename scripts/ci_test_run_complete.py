#!/usr/bin/env python3
"""Fails when a test program in a `cargo test` log started but never reported
its result. Such a program ended early (for example a test that calls `_exit`),
and cargo reports success for it when the exit code is 0, hiding every test
that had not run or had failed.

Usage: ci_test_run_complete.py LOG
"""
import re
import sys

ANSI = re.compile(r"\x1b\[[0-9;]*m")
PROGRAM = re.compile(r"^\s*(?:Running (?:unittests )?(.+ \(.+\))|(Doc-tests .+))$")
STARTED = re.compile(r"^running (\d+) tests?$")
RESULT = re.compile(
    r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured;"
)


def incomplete(lines):
    """(programs seen, [(program, tests it announced, or None)] without a result)."""
    programs = []
    for raw in lines:
        line = ANSI.sub("", raw).rstrip("\r\n")
        if found := PROGRAM.match(line):
            programs.append([found[1] or found[2], None, False])
        elif not programs:
            continue
        # A test may run another test program and show its output, so only the
        # first announcement counts, and only a result for that many tests.
        elif programs[-1][1] is None and (found := STARTED.match(line)):
            programs[-1][1] = int(found[1])
        elif found := RESULT.search(line):
            if sum(map(int, found.groups())) == programs[-1][1]:
                programs[-1][2] = True
    return len(programs), [(name, count) for name, count, done in programs if not done]


def main(arguments):
    if len(arguments) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    with open(arguments[0], encoding="utf-8", errors="replace") as log:
        seen, missing = incomplete(log)
    if not seen:
        print("No test program was found in the log.", file=sys.stderr)
        return 1
    for name, count in missing:
        started = "never started its tests" if count is None else f"started {count} tests"
        print(f"INCOMPLETE: {name} {started} and gave no result.", file=sys.stderr)
    if missing:
        return 1
    print(f"All {seen} test programs reported a result.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
