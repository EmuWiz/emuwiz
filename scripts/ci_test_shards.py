#!/usr/bin/env python3
"""Partition one CI tier's tests into parallel shards.

Each shard owns an ordered group of libtest name filters (substring matches).
Shard k runs the tests matching any of its own filters and `--skip`s every
filter of the shards before it; the last shard skips every filter. A test
therefore runs in exactly one shard: the first whose group it matches, or
the last. Every shard runs the same test programs, built once for the whole
run (scripts/ci_test_programs.py).

  ci_test_shards.py shards TIER        JSON list of shard names
  ci_test_shards.py packages TIER      package arguments, one per line
  ci_test_shards.py selection SHARD    libtest arguments, one per line
  ci_test_shards.py check DIR          verify DIR/<shard>.all and DIR/<shard>.selected

`check` reads the `--list` output that every shard captured from its programs: the complete enumeration (`.all`) must be identical in
every shard, and the shards' selected enumerations must be pairwise disjoint
and together equal it. Ignored tests are listed too, so they are covered.
Doc tests are not sharded: the build job runs all of them.
"""
from __future__ import annotations

import collections
import json
import pathlib
import re
import sys

# Groups balance wall time only: moving a module can shift the balance but
# never drops or duplicates a test (the coverage job proves the partition).
# Measured 2026-12-13 from CI logs: each test's time recovered from the
# completion times of libtest's schedule (name order, 4 threads), scaled to the
# median of 24 runs per shard. Simulating that schedule reproduces the measured
# medians of the former groups (minutes: recovery 12.6, dat 5.5, gui-v2 8.9,
# rest 15.6) and predicts 11.8, 10.7, 10.2 and 10.5 for these. A shard's name
# says what it was built around; moved groups are listed after its own.
SHARDS: list[tuple[str, list[str]]] = [
    # The longest single test (about 390 s) is an interrupted-apply
    # crash-injection test; it sets this shard's floor, so the shard also
    # takes the core database group and one GUI group beside it.
    ("recovery", ["interrupted_apply_tests::", "database::", "gui_v2::tests::simple_shell_ui::"]),
    ("dat", ["dat::", "cheat_finder::", "memory_card_inventory::"]),
    ("gui-v2", ["gui_v2::", "memory_card_manager::"]),
    ("rest", []),
]

# The gui tier tests one crate, so it has no
# recovery or dat group to balance: its own partition splits that crate's
# measured cost in two (FORGE 2026-11-27: predicted 325 / 351 s, was 541 / 131 s).
# gui-tier-v2 takes three large gui_v2 groups; gui-tier-other takes the rest
# of gui_v2 and everything outside it. These names are distinct from SHARDS so
# a shard name alone still determines its selection, and a tier cannot run the
# other's skip list.
GUI_TIER_SHARDS: list[tuple[str, list[str]]] = [
    ("gui-tier-v2", ["gui_v2::tests::", "gui_v2::retroarch_journey_tests::", "gui_v2::vice_evidence::"]),
    ("gui-tier-other", []),
]

PACKAGES = {
    "gui": ["-p", "archivefs-gui"],
    "core": ["-p", "archivefs-core"],
    # Rust-only changes: exactly the full tier's tests, without its packaging jobs.
    "code": ["--workspace"],
    "full": ["--workspace"],
}

RUNNING = re.compile(r"^\s*(Running \S+(?: \S+)*?|Doc-tests \S+)\s*$")
HASH = re.compile(r"-[0-9a-f]{16}(?=\)$)")
LISTED = re.compile(r"^(.*): (test|bench)$")


def shards(tier: str) -> list[str]:
    if tier == "docs":
        return []  # no test job runs
    if tier not in PACKAGES:
        raise SystemExit(f"unknown CI tier: {tier}")
    return [name for name, _ in (GUI_TIER_SHARDS if tier == "gui" else SHARDS)]


def selection(shard: str) -> list[str]:
    for partition in (SHARDS, GUI_TIER_SHARDS):
        names = [name for name, _ in partition]
        if shard in names:
            break
    else:
        raise SystemExit(f"unknown test shard: {shard}")
    index = names.index(shard)
    own = partition[index][1]
    if (index == len(partition) - 1) != (not own):
        raise SystemExit("only the last shard may (and must) have no filters")
    # The last shard has no filters of its own, so it skips every group.
    skips = [arg for _, group in partition[:index] for f in group for arg in ("--skip", f)]
    return [*own, *skips]


def parse_listing(text: str) -> collections.Counter[str]:
    """Each listed test keyed by the test binary that lists it."""
    tests: collections.Counter[str] = collections.Counter()
    binary = None
    for raw in text.splitlines():
        line = re.sub(r"\x1b\[[0-9;]*m", "", raw)
        header = RUNNING.match(line)
        if header:
            binary = HASH.sub("", header.group(1))
            continue
        listed = LISTED.match(line)
        if listed:
            if binary is None:
                raise SystemExit(f"test listed before any test binary: {line}")
            tests[f"{binary} :: {listed.group(1)}"] += 1
    return tests


def check(directory: pathlib.Path) -> None:
    alls = sorted(directory.glob("*.all"))
    expected = set(json.loads((directory / "shards.json").read_text()))
    names = {path.stem for path in alls}
    absent = sorted(expected - names)
    if absent:
        # Still a failure: without a shard's list the partition is unproven. Its
        # own job holds the cause, usually a build or runner failure, not a gap.
        raise SystemExit(f"no enumeration from shard(s) {absent}: this is a consequence of that shard "
                         "failing before it finished building, not a shard coverage defect; "
                         "fix or rerun that shard")
    selected_paths = {path.stem for path in directory.glob("*.selected")}
    if names != selected_paths:
        raise SystemExit(f"shards without both enumerations: {sorted(names ^ selected_paths)}")
    if names != expected:
        raise SystemExit(f"enumerated shards {sorted(names)} differ from planned {sorted(expected)}")
    reference = None
    union: collections.Counter[str] = collections.Counter()
    for path in alls:
        complete = parse_listing(path.read_text())
        if not complete:
            raise SystemExit(f"{path.name}: no tests enumerated")
        if reference is None:
            reference = complete
        elif complete != reference:
            raise SystemExit(f"{path.name}: complete enumeration differs between shards")
        chosen = parse_listing(path.with_suffix(".selected").read_text())
        if chosen - complete:
            raise SystemExit(f"{path.stem}: selected tests missing from its own build: "
                             f"{sorted(chosen - complete)[:5]}")
        union += chosen
        print(f"{path.stem}: {sum(chosen.values())} of {sum(complete.values())} tests")
    duplicated = sorted(name for name, count in union.items() if count > reference[name])
    missing = sorted(reference - union)
    if duplicated or missing:
        raise SystemExit(f"shard partition is not exact: {len(missing)} missing {missing[:5]}, "
                         f"{len(duplicated)} in more than one shard {duplicated[:5]}")
    print(f"exact partition: {sum(reference.values())} tests, each in exactly one shard")


def main(argv: list[str]) -> None:
    if len(argv) != 3:
        raise SystemExit(__doc__)
    command, value = argv[1], argv[2]
    if command == "shards":
        print(json.dumps(shards(value), separators=(",", ":")))
    elif command == "packages":
        if value not in PACKAGES:
            raise SystemExit(f"unknown CI tier: {value}")
        print("\n".join(PACKAGES[value]))
    elif command == "selection":
        for arg in selection(value):
            print(arg)
    elif command == "check":
        check(pathlib.Path(value))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
