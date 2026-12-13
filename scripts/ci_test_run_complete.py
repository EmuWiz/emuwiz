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
PROGRAM = re.compile(r"(?:Running (?:unittests )?\S+ \(.+\)|Doc-tests \S+)$")
STARTED = re.compile(r"running (\d+) tests?$")
RESULT = re.compile(
    r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured;"
)


def incomplete(lines):
    """(programs named by cargo, size of a run without a result or None, programs without a run).

    Cargo names each program on stderr and the program reports on stdout, so the
    two can arrive in either order; only the stdout lines are followed. Cargo
    runs one program at a time, so a run that starts inside an open one belongs
    to a test that starts another test program (some end it early on purpose).
    """
    programs = runs = 0
    current = None
    for raw in lines:
        line = ANSI.sub("", raw).rstrip("\r\n")
        if PROGRAM.search(line):
            programs += 1
        elif found := STARTED.search(line):
            if current is None:
                runs += 1
                current = int(found[1])
        elif found := RESULT.search(line):
            if sum(map(int, found.groups())) == current:
                current = None
    return programs, current, max(0, programs - runs)


def main(arguments):
    if len(arguments) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    with open(arguments[0], encoding="utf-8", errors="replace") as log:
        seen, missing, silent = incomplete(log)
    if not seen:
        print("No test program was found in the log.", file=sys.stderr)
        return 1
    if missing is not None:
        print(f"INCOMPLETE: a test program started {missing} tests and gave no result.", file=sys.stderr)
    if silent:
        print(f"INCOMPLETE: {silent} test program(s) never started their tests.", file=sys.stderr)
    if missing is not None or silent:
        return 1
    print(f"All {seen} test programs reported a result.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
