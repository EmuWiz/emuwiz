#!/usr/bin/env python3
"""Refuse a release whose CodeQL analyses show a serious result that today's baseline does not.

  codeql_release_gate.py check <commit>      exit 1 on a new serious result or a missing analysis
  codeql_release_gate.py baseline <commit>   rewrite the baseline from that commit (a reviewed change)

Serious: security-severity 7.0 or higher (high, critical), or severity error. A result is identified by
language, rule, file and GitHub's line fingerprint, so moving a line does not make it new. Every language
must have an analysis of exactly this commit from .github/workflows/codeql.yml.
"""

from __future__ import annotations

import collections
import json
import os
import pathlib
import re
import subprocess
import sys

REPO = os.environ.get("GITHUB_REPOSITORY", "EmuWiz/emuwiz")
LANGUAGES = ("actions", "c-cpp", "javascript-typescript", "python", "rust")
WORKFLOW = ".github/workflows/codeql.yml:"
BASELINE = pathlib.Path(__file__).with_name("codeql_release_baseline.json")


def api(path: str, accept: str = "application/vnd.github+json"):
    out = subprocess.run(["gh", "api", "-H", f"Accept: {accept}", path], check=True, capture_output=True, timeout=300)
    return json.loads(out.stdout)


def analyses(commit: str) -> dict:
    """The newest error-free analysis of this commit for each language."""
    found = {}
    for page in range(1, 21):
        listed = api(f"repos/{REPO}/code-scanning/analyses?tool_name=CodeQL&per_page=100&page={page}")
        for a in listed:   # newest first
            language = str(a.get("category", "")).removeprefix("/language:")
            if (a.get("commit_sha") == commit and not a.get("error")
                    and str(a.get("analysis_key", "")).startswith(WORKFLOW)):
                found.setdefault(language, a["id"])
        if len(listed) < 100 or all(language in found for language in LANGUAGES):
            break
    return found


def serious(sarif: dict, language: str) -> collections.Counter:
    keys = collections.Counter()
    for one in sarif["runs"]:
        tool = one["tool"]
        rules = {r["id"]: r for part in [tool["driver"], *tool.get("extensions", [])] for r in part.get("rules", [])}
        for result in one["results"]:
            rule = rules.get(result.get("ruleId"))
            if rule is not None:   # a result whose rule is not described counts as serious
                properties = rule.get("properties", {})
                level = result.get("level") or rule.get("defaultConfiguration", {}).get("level")
                if (level != "error" and properties.get("problem.severity") != "error"
                        and float(properties.get("security-severity", 0)) < 7.0):
                    continue
            where = (result.get("locations") or [{}])[0].get("physicalLocation", {})
            line = (result.get("partialFingerprints") or {}).get("primaryLocationLineHash") \
                or f"line{where.get('region', {}).get('startLine')}"
            keys[(language, result.get("ruleId"), where.get("artifactLocation", {}).get("uri"), line)] += 1
    return keys


def current(commit: str) -> collections.Counter:
    found = analyses(commit)
    missing = [language for language in LANGUAGES if language not in found]
    if missing:
        raise SystemExit(f"CodeQL: no analysis of {commit} for {', '.join(missing)}")
    keys = collections.Counter()
    for language in LANGUAGES:
        sarif = api(f"repos/{REPO}/code-scanning/analyses/{int(found[language])}", "application/sarif+json")
        keys += serious(sarif, language)
    return keys


def main(argv) -> int:
    if len(argv) != 2 or argv[0] not in ("check", "baseline") or not re.fullmatch(r"[0-9a-f]{40}", argv[1]):
        print(__doc__, file=sys.stderr)
        return 2
    mode, commit = argv
    keys = current(commit)
    if mode == "baseline":
        entries = sorted([*key, count] for key, count in keys.items())
        BASELINE.write_text(json.dumps({"commit": commit, "results": entries}, indent=1) + "\n")
        print(f"baseline: {sum(keys.values())} serious result(s) from {commit}")
        return 0
    known = collections.Counter({tuple(e[:4]): e[4] for e in json.loads(BASELINE.read_text())["results"]})
    new = keys - known
    for (language, rule, path, _), count in sorted(new.items(), key=str):
        print(f"CodeQL: new serious result: {language} {rule} {path} (x{count})", file=sys.stderr)
    if new:
        return 1
    print(f"CodeQL: no new serious result on {commit} ({sum(keys.values())} known)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
