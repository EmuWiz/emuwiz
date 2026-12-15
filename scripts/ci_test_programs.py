#!/usr/bin/env python3
"""Build the workspace's test programs once per CI run and run those exact files elsewhere.

  ci_test_programs.py pack MESSAGES OUT COMMIT   OUT/manifest.json and OUT/programs.tar.zst from
                                                 `cargo test --no-run --message-format=json` output
  ci_test_programs.py unpack IN COMMIT           put them back under target/debug and verify them
  ci_test_programs.py run (--workspace | -p PACKAGE...) [--lib | --test NAME] [-- LIBTEST ARGS]
  ci_test_programs.py compare CARGO_LIST         this runner must list exactly the tests cargo lists

`run` does what `cargo test --no-fail-fast` does for a program: it starts each
one in its package's folder with CARGO_MANIFEST_DIR set, names it in the
same "Running" line, and fails if any program fails. Doc tests need the
compiler and are not programs; the build job runs them.

Everything fails closed. `unpack` refuses another commit's programs, a missing
or extra file, and any file whose SHA-256 differs from the one recorded where
it was built. `run` refuses to start without a manifest that `unpack` (or
`pack`) verified, and a selection that matches no program is an error.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
MANIFEST = "manifest.json"
ARCHIVE = "programs.tar.zst"
# The verified manifest, beside the programs it describes.
VERIFIED = "target/debug/ci-test-programs.json"
PROGRAM_PATH = re.compile(r"target/debug/(?:deps/)?[A-Za-z0-9_-]+")
COMMIT = re.compile(r"[0-9a-f]{40}")


def fail(message: str) -> None:
    raise SystemExit(f"ci_test_programs: {message}")


def sha256(path: pathlib.Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def checked_commit(commit: str) -> str:
    return commit if COMMIT.fullmatch(commit) else fail(f"not a full commit id: {commit!r}")


def relative(path: str, root: pathlib.Path) -> str:
    try:
        return pathlib.Path(path).relative_to(root).as_posix()
    except ValueError:
        fail(f"outside the repository: {path}")


def programs(messages: str, root: pathlib.Path) -> list[dict]:
    """The test programs, and the ordinary programs integration tests start."""
    found = {}
    finished = False
    for line in messages.splitlines():
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        finished = finished or (message.get("reason") == "build-finished" and message.get("success") is True)
        if message.get("reason") != "compiler-artifact" or not message.get("executable"):
            continue
        target, test = message["target"], message["profile"]["test"]
        kind = target["kind"][0]
        if not test and kind != "bin":
            continue  # examples: built to prove they compile, started by nothing
        folder = pathlib.Path(message["manifest_path"]).parent
        path = relative(message["executable"], root)
        if not PROGRAM_PATH.fullmatch(path):
            fail(f"unexpected program path: {path}")
        found[path] = {"package": folder.name, "folder": relative(str(folder), root), "name": target["name"],
                       "kind": kind, "source": relative(target["src_path"], folder), "test": test, "path": path}
    if not finished:
        fail("cargo did not report a finished build")
    if not any(program["test"] for program in found.values()):
        fail("cargo reported no test program")
    # Cargo's order: by package, then the library, programs and integration tests.
    rank = {"lib": 0, "bin": 1}
    return sorted(found.values(), key=lambda p: (p["package"], rank.get(p["kind"], 2), p["name"], not p["test"]))


def pack(messages: pathlib.Path, out: pathlib.Path, commit: str, root: pathlib.Path = ROOT) -> None:
    listed = programs(messages.read_text(encoding="utf-8"), root)
    for program in listed:
        path = root / program["path"]
        program["sha256"], program["size"] = sha256(path), path.stat().st_size
    out.mkdir(parents=True, exist_ok=True)
    manifest = json.dumps({"commit": checked_commit(commit), "programs": listed}, indent=1) + "\n"
    (out / MANIFEST).write_text(manifest, encoding="utf-8")
    # Every program holds its own copy of the same libraries: a long window finds them.
    subprocess.run(["tar", "--create", "--file", str(out / ARCHIVE), "--use-compress-program", "zstd -T0 -3 --long=27",
                    "--directory", str(root), "--", *(program["path"] for program in listed)], check=True)
    (root / VERIFIED).write_text(manifest, encoding="utf-8")
    total = sum(program["size"] for program in listed)
    print(f"{len(listed)} programs, {total / 2**20:.0f} MiB, packed {(out / ARCHIVE).stat().st_size / 2**20:.0f} MiB")


def unpack(source: pathlib.Path, commit: str, root: pathlib.Path = ROOT) -> None:
    text = (source / MANIFEST).read_text(encoding="utf-8")
    manifest = json.loads(text)
    if manifest["commit"] != checked_commit(commit):
        fail(f"the programs were built from {manifest['commit']}, this run checks {commit}")
    expected = [program["path"] for program in manifest["programs"]]
    if not expected or len(set(expected)) != len(expected):
        fail("the manifest lists no programs, or one twice")
    for path in expected:
        if not PROGRAM_PATH.fullmatch(path):
            fail(f"unexpected program path: {path}")
    if (root / "target" / "debug").exists():
        fail("target/debug already exists; the programs must not mix with another build")
    archive = ["--file", str(source / ARCHIVE), "--use-compress-program", "zstd -d --long=27"]
    held = subprocess.run(["tar", "--list", *archive], check=True, capture_output=True, text=True).stdout.splitlines()
    if sorted(held) != sorted(expected):
        fail(f"the archive does not hold exactly the listed programs: {sorted(set(held) ^ set(expected))[:5]}")
    subprocess.run(["tar", "--extract", *archive, "--directory", str(root), "--no-same-owner"], check=True)
    for program in manifest["programs"]:
        path = root / program["path"]
        if path.is_symlink() or not path.is_file() or sha256(path) != program["sha256"]:
            fail(f"not the program that was built: {program['path']}")
    (root / VERIFIED).write_text(text, encoding="utf-8")
    print(f"{len(expected)} programs built from {commit}, every SHA-256 as recorded")


def run(options: argparse.Namespace, arguments: list[str], root: pathlib.Path = ROOT, stdout=None) -> int:
    try:
        manifest = json.loads((root / VERIFIED).read_text(encoding="utf-8"))
    except FileNotFoundError:
        fail("no verified test programs here; run unpack first")
    known = {program["package"] for program in manifest["programs"]}
    if unknown := set(options.package) - known:
        fail(f"no such package: {sorted(unknown)}")
    chosen = [program for program in manifest["programs"] if program["test"]
              and (not options.package or program["package"] in options.package)
              and (not options.lib or program["kind"] == "lib")
              and (not options.test or (program["kind"], program["name"]) == ("test", options.test))]
    if not chosen:
        fail("no test program matches this selection")
    failed = []
    for program in chosen:
        unit = "" if program["kind"] == "test" else "unittests "
        # One stream, flushed first, so a log keeps each heading above its program's output.
        print(f"     Running {unit}{program['source']} ({program['path']})", flush=True, file=stdout)
        folder = root / program["folder"]
        result = subprocess.run([str(root / program["path"]), *arguments], cwd=folder, stdout=stdout, check=False,
                                env={**os.environ, "CARGO_MANIFEST_DIR": str(folder)})
        if result.returncode != 0:
            failed.append(f"{program['package']} {program['source']} (exit {result.returncode})")
    if failed:
        print(f"error: {len(failed)} test program(s) failed:", *failed, sep="\n    ", file=sys.stderr, flush=True)
    return 1 if failed else 0


def compare(cargo_list: pathlib.Path, root: pathlib.Path = ROOT) -> None:
    sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
    from ci_test_shards import parse_listing
    cargo = parse_listing(cargo_list.read_text(encoding="utf-8"))
    documentation = {name for name in cargo if name.startswith("Doc-tests ")}
    own_list = cargo_list.with_suffix(".own")
    with own_list.open("w+", encoding="utf-8") as out:
        if run(argparse.Namespace(package=[], lib=False, test=None), ["--list"], root, stdout=out):
            fail("a test program could not list its tests")
    own = parse_listing(own_list.read_text(encoding="utf-8"))
    for name in documentation:
        del cargo[name]
    if not own or own != cargo:
        fail(f"cargo lists {sum(cargo.values())} tests, the packed programs {sum(own.values())}; "
             f"first differences: {sorted((own - cargo) + (cargo - own))[:5]}")
    print(f"the packed programs list exactly cargo's {sum(own.values())} tests ({len(documentation)} doc tests run apart)")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("pack")
    command.add_argument("messages", type=pathlib.Path)
    command.add_argument("out", type=pathlib.Path)
    command.add_argument("commit")
    command = commands.add_parser("unpack")
    command.add_argument("source", type=pathlib.Path)
    command.add_argument("commit")
    command = commands.add_parser("run")
    which = command.add_mutually_exclusive_group(required=True)
    which.add_argument("--workspace", action="store_true")
    which.add_argument("-p", "--package", action="append", default=[])
    one = command.add_mutually_exclusive_group()
    one.add_argument("--lib", action="store_true")
    one.add_argument("--test")
    command = commands.add_parser("compare")
    command.add_argument("cargo_list", type=pathlib.Path)
    # Everything after the first `--` belongs to the test programs, unread.
    split = argv.index("--") if "--" in argv else len(argv)
    options = parser.parse_args(argv[:split])
    if split < len(argv) and options.command != "run":
        parser.error("only run passes arguments on")
    if options.command == "pack":
        pack(options.messages, options.out, options.commit)
    elif options.command == "unpack":
        unpack(options.source, options.commit)
    elif options.command == "compare":
        compare(options.cargo_list)
    else:
        return run(options, argv[split + 1:])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
