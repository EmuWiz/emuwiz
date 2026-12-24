#!/usr/bin/env python3
"""Clippy warning ratchet against a per-warning baseline.

Each existing warning is recorded once as a fingerprint: lint code, file and
message. Line and column are left out so unrelated edits that move a warning
do not count as new. A warning whose fingerprint (or an extra copy of one)
is not in the baseline fails the check, even when another warning was fixed
and the total stays the same.

  clippy_ratchet.py check CLIPPY_JSON BASELINE
  clippy_ratchet.py count CLIPPY_JSON
  clippy_ratchet.py write CLIPPY_JSON BASELINE [--initial]
  clippy_ratchet.py errors CLIPPY_JSON

`errors` prints the compiler's errors (code, message, file:line) when Clippy
itself failed, at most MAX_ERRORS of them, so a failed run names what broke.

`write` only removes fixed warnings from an existing baseline; it refuses to
add any. `--initial` creates a baseline that does not exist yet.
"""
from __future__ import annotations

import collections
import json
import pathlib
import re
import sys

Fingerprint = tuple[str, str, str]

HEADER = (
    "# Clippy warning baseline: one JSON [lint, file, message] per existing warning.\n"
    "# Fix warnings and regenerate with `scripts/clippy-ratchet.sh --write-baseline`;\n"
    "# that refuses to add entries. Never add entries to make a PR pass.\n"
)


# A warning whose primary span is inside the Rust standard library (for example
# one raised through a core macro) is reported under CI's remapped source path
# /rustc/<commit>/library/... but, on a machine with the rust-src component,
# under <toolchain>/lib/rustlib/src/rust/library/... . Both name the same file,
# so they share one identity; workspace paths are never rewritten.
RUST_SOURCE = "<rust-src>/"
_RUST_SOURCE_PATHS = (
    re.compile(r"^/rustc/[0-9a-f]{7,64}/(library/.+)$"),
    re.compile(r"^.+/lib/rustlib/src/rust/(library/.+)$"),
)


def canonical_file(file: str) -> str:
    for pattern in _RUST_SOURCE_PATHS:
        match = pattern.match(file)
        if match:
            return RUST_SOURCE + match.group(1)
    return file


def warnings(clippy_json: pathlib.Path) -> collections.Counter[Fingerprint]:
    # One warning is reported once per target that compiles the file, so
    # deduplicate on its exact location before dropping line and column.
    seen: set[tuple[str, str, int, int, str]] = set()
    for line in clippy_json.read_text(encoding="utf-8").splitlines():
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if not isinstance(msg, dict) or msg.get("reason") != "compiler-message":
            continue
        diag = msg["message"]
        if diag.get("level") != "warning" or not diag.get("spans"):
            continue
        span = next((s for s in diag["spans"] if s.get("is_primary")), diag["spans"][0])
        code = (diag.get("code") or {}).get("code", "")
        seen.add((code, span["file_name"], span["line_start"], span["column_start"], diag["message"]))
    return collections.Counter((code, canonical_file(file), message) for code, file, _, _, message in seen)


def read_baseline(path: pathlib.Path) -> collections.Counter[Fingerprint]:
    entries: collections.Counter[Fingerprint] = collections.Counter()
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        item = json.loads(line)
        if not (isinstance(item, list) and len(item) == 3 and all(isinstance(x, str) for x in item)):
            raise ValueError(f"{path}:{number}: expected [lint, file, message]")
        code, file, message = item
        entries[(code, canonical_file(file), message)] += 1
    return entries


MAX_ERRORS = 40


def errors(clippy_json: pathlib.Path) -> list[str]:
    """The compiler's errors, each once, as "error[CODE]: message" with its
    primary location on a "  --> file:line:column" line."""
    shown: list[str] = []
    for line in clippy_json.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if not isinstance(msg, dict) or msg.get("reason") != "compiler-message":
            continue
        diag = msg.get("message") or {}
        if not str(diag.get("level", "")).startswith("error") or not diag.get("spans"):
            continue
        span = next((s for s in diag["spans"] if s.get("is_primary")), diag["spans"][0])
        code = (diag.get("code") or {}).get("code") or ""
        head = f"error[{code}]: {diag.get('message', '')}" if code else f"error: {diag.get('message', '')}"
        entry = f"{head}\n  --> {span.get('file_name')}:{span.get('line_start')}:{span.get('column_start')}"
        if entry not in shown:
            shown.append(entry)
    return shown


def write_baseline(path: pathlib.Path, entries: collections.Counter[Fingerprint]) -> None:
    lines = sorted(json.dumps(list(fp), ensure_ascii=False) for fp in entries.elements())
    path.write_text(HEADER + "".join(f"{line}\n" for line in lines), encoding="utf-8")


def describe(fingerprint: Fingerprint, copies: int) -> str:
    code, file, message = fingerprint
    extra = f" (+{copies})" if copies > 1 else ""
    return f"  {file}: [{code or 'warning'}] {message}{extra}"


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[0] not in {"check", "count", "write", "errors"}:
        print(__doc__, file=sys.stderr)
        return 2
    if argv[0] == "errors":
        found = errors(pathlib.Path(argv[1]))
        for entry in found[:MAX_ERRORS]:
            print(entry, file=sys.stderr)
        if len(found) > MAX_ERRORS:
            print(f"... and {len(found) - MAX_ERRORS} more compiler error(s)", file=sys.stderr)
        return 0
    command, current = argv[0], warnings(pathlib.Path(argv[1]))
    if command == "count":
        print(sum(current.values()))
        return 0
    if len(argv) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    baseline_path = pathlib.Path(argv[2])
    if command == "write":
        if "--initial" in argv[3:]:
            if baseline_path.exists():
                print(f"error: {baseline_path} already exists; --initial only creates one.", file=sys.stderr)
                return 1
        else:
            added = current - read_baseline(baseline_path)
            if added:
                print("error: refusing to add warnings to the baseline; fix them instead:", file=sys.stderr)
                for fingerprint, copies in sorted(added.items()):
                    print(describe(fingerprint, copies), file=sys.stderr)
                return 1
        write_baseline(baseline_path, current)
        print(f"Clippy baseline written: {sum(current.values())} warnings")
        return 0

    baseline = read_baseline(baseline_path)
    new, fixed = current - baseline, baseline - current
    print(f"Clippy warnings: {sum(current.values())} (baseline {sum(baseline.values())})")
    if new:
        print(f"error: {sum(new.values())} Clippy warning(s) not in {baseline_path}; fix them:", file=sys.stderr)
        for fingerprint, copies in sorted(new.items()):
            print(describe(fingerprint, copies), file=sys.stderr)
        return 1
    if fixed:
        print(f"note: {sum(fixed.values())} baseline warning(s) fixed; run "
              "scripts/clippy-ratchet.sh --write-baseline to lock in the improvement.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
