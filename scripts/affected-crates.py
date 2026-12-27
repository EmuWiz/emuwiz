#!/usr/bin/env python3
"""Which workspace crates does a change affect, and so which crates need their tests run?

    scripts/affected-crates.py --base BASE --head HEAD [--root DIR]

Reads the files that changed between the merge base of BASE and HEAD, maps each to its
workspace crate, then adds every crate that depends on a changed crate (path dependencies,
including dev- and build-dependencies, followed transitively). Prints which crates and why,
then one line `cargo-args: -p a -p b` for `cargo test`.

Exit status: 0 an affected set was found; 3 the change touches something that affects every
crate (the workspace manifest, lockfile, toolchain or cargo config, or a top-level folder the
tests read), so only a FULL run is meaningful; 4 no crate is affected (documents only).
This only chooses tests; it never weakens a check, and it never calls itself a full run.
"""
import argparse
import fnmatch
import glob
import os
import subprocess
import sys
import tomllib

# A change here can alter every crate's build or tests: run everything.
EVERYTHING = ("Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", "deny.toml", "clippy.toml", "rustfmt.toml")
EVERYTHING_PREFIXES = (".cargo/", "assets/", "tests/", "scripts/", "third_party/", ".gitlab-ci", ".github/workflows/")
NO_CRATE_PREFIXES = ("docs/", ".github/")


def loose(text):
    """The package name and every `path = "..."` of a Cargo.toml, found line by line (used only when tomllib cannot parse it)."""
    import re
    m = re.search(r'^\[package\]\s*$(.*?)(?=^\[|\Z)', text, re.M | re.S)
    name = re.search(r'^name\s*=\s*"([^"]+)"', m.group(1) if m else text, re.M)
    if not name:
        sys.exit("affected-crates: cannot read a package name from a Cargo.toml")
    deps = {f"p{i}": {"path": p} for i, p in enumerate(re.findall(r'\bpath\s*=\s*"([^"]+)"', text))}
    return {"package": {"name": name.group(1)}, "dependencies": deps}


def load_members(root):
    with open(os.path.join(root, "Cargo.toml"), "rb") as f:
        ws = tomllib.load(f).get("workspace", {})
    members = {}
    for pat in ws.get("members", []):
        for d in sorted(glob.glob(os.path.join(root, pat))):
            toml = os.path.join(d, "Cargo.toml")
            if os.path.isfile(toml):
                with open(toml, "rb") as f:
                    raw = f.read()
                try:
                    pkg = tomllib.loads(raw.decode())
                except tomllib.TOMLDecodeError:
                    pkg = loose(raw.decode())  # cargo accepts newer TOML than tomllib: read only what we need
                members[os.path.relpath(d, root)] = (pkg["package"]["name"], pkg)
    return members


def dep_tables(pkg):
    for key in ("dependencies", "dev-dependencies", "build-dependencies"):
        yield pkg.get(key, {})
    for t in pkg.get("target", {}).values():
        for key in ("dependencies", "dev-dependencies", "build-dependencies"):
            yield t.get(key, {})


def reverse_deps(root, members):
    """name -> set of crate names that depend on it through a path dependency."""
    by_dir = {os.path.normpath(d): name for d, (name, _) in members.items()}
    rdeps = {name: set() for name, _ in members.values()}
    for d, (name, pkg) in members.items():
        for table in dep_tables(pkg):
            for spec in table.values():
                if isinstance(spec, dict) and "path" in spec:
                    target = os.path.normpath(os.path.join(d, spec["path"]))
                    dep = by_dir.get(target)
                    if dep and dep != name:
                        rdeps[dep].add(name)
    return rdeps


def changed_files(root, base, head):
    out = subprocess.run(["git", "-C", root, "diff", "--name-only", f"{base}...{head}"], capture_output=True, text=True)
    if out.returncode:
        sys.exit("affected-crates: git diff failed: " + out.stderr.strip())
    return [l for l in out.stdout.splitlines() if l]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True)
    ap.add_argument("--head", required=True)
    ap.add_argument("--root", default=".")
    a = ap.parse_args()
    root = os.path.abspath(a.root)
    members = load_members(root)
    files = changed_files(root, a.base, a.head)
    why, wide = {}, []
    for f in files:
        if f in EVERYTHING or f.startswith(EVERYTHING_PREFIXES):
            wide.append(f)
            continue
        owner = next((name for d, (name, _) in members.items() if f.startswith(d + "/")), None)
        if owner:
            why.setdefault(owner, []).append(f)
        elif not f.startswith(NO_CRATE_PREFIXES) and not fnmatch.fnmatch(f, "*.md"):
            wide.append(f)  # an unknown top-level path: be safe
    print(f"changed files: {len(files)}")
    if wide:
        print("EVERY CRATE is affected by: " + ", ".join(wide[:8]) + (" ..." if len(wide) > 8 else ""))
        print("verdict: this change needs a FULL run; --affected cannot narrow it")
        return 3
    rdeps = reverse_deps(root, members)
    affected = {}
    for c, fs in why.items():
        affected[c] = f"changed ({len(fs)} file{'s' if len(fs) != 1 else ''})"
    queue = list(why)
    while queue:
        c = queue.pop()
        for dep in sorted(rdeps.get(c, ())):
            if dep not in affected:
                affected[dep] = f"depends on {c}"
                queue.append(dep)
    if not affected:
        print("no crate is affected (documents only)")
        return 4
    for c in sorted(affected):
        print(f"  {c}: {affected[c]}")
    print("cargo-args: " + " ".join(f"-p {c}" for c in sorted(affected)))
    print("this selects tests for the affected crates only; it is NOT a full run")
    return 0


if __name__ == "__main__":
    sys.exit(main())
