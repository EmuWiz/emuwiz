#!/usr/bin/env python3
"""Tests for scripts/ci_test_programs.py with small shell scripts as programs."""
from __future__ import annotations

import argparse
import contextlib
import io
import json
import pathlib
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import ci_test_programs as programs  # noqa: E402

COMMIT = "a" * 40
PASSES = '#!/bin/sh\ntest "$(basename "$CARGO_MANIFEST_DIR")" = archivefs-core && test -f Cargo.toml\n'


def artifact(root, name, kind, test, path):
    folder = root / "crates" / "archivefs-core"
    return json.dumps({"reason": "compiler-artifact", "executable": str(root / path),
                       "manifest_path": str(folder / "Cargo.toml"), "profile": {"test": test},
                       "target": {"name": name, "kind": [kind], "src_path": str(folder / "src/lib.rs")}})


class Programs(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.built = pathlib.Path(self.tmp.name) / "built"
        self.out = pathlib.Path(self.tmp.name) / "out"
        self.messages = pathlib.Path(self.tmp.name) / "messages.json"
        self.quiet = contextlib.redirect_stdout(io.StringIO())
        self.quiet.__enter__()
        self.addCleanup(self.quiet.__exit__, None, None, None)

    def checkout(self, root):
        folder = root / "crates" / "archivefs-core"
        folder.mkdir(parents=True)
        (folder / "Cargo.toml").write_text("")

    def pack(self, body=PASSES, finished=True):
        self.checkout(self.built)
        path = "target/debug/deps/core-1"
        (self.built / path).parent.mkdir(parents=True)
        (self.built / path).write_text(body)
        (self.built / path).chmod(0o755)
        lines = [artifact(self.built, "core", "lib", True, path)]
        if finished:
            lines.append(json.dumps({"reason": "build-finished", "success": True}))
        self.messages.write_text("\n".join(lines))
        programs.pack(self.messages, self.out, COMMIT, self.built)

    def fresh(self):
        root = pathlib.Path(self.tmp.name) / "fresh"
        shutil.rmtree(root, ignore_errors=True)
        self.checkout(root)
        return root

    def run_in(self, root, package=("archivefs-core",), test=None):
        options = argparse.Namespace(package=list(package), lib=False, test=test)
        with (pathlib.Path(self.tmp.name) / "run.log").open("w") as log:
            return programs.run(options, [], root, stdout=log)

    def test_the_packed_program_runs_in_its_package_folder_elsewhere(self):
        self.pack()
        root = self.fresh()
        programs.unpack(self.out, COMMIT, root)
        self.assertEqual(self.run_in(root), 0)

    def test_a_failing_program_fails_the_run(self):
        self.pack("#!/bin/sh\nexit 101\n")
        root = self.fresh()
        programs.unpack(self.out, COMMIT, root)
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(self.run_in(root), 1)

    def test_another_commit_a_changed_digest_or_an_old_build_is_refused(self):
        self.pack()
        with self.assertRaisesRegex(SystemExit, "built from"):
            programs.unpack(self.out, "b" * 40, self.fresh())
        root = self.fresh()
        (root / "target/debug").mkdir(parents=True)
        with self.assertRaisesRegex(SystemExit, "already exists"):
            programs.unpack(self.out, COMMIT, root)
        manifest = json.loads((self.out / programs.MANIFEST).read_text())
        manifest["programs"][0]["sha256"] = "0" * 64
        (self.out / programs.MANIFEST).write_text(json.dumps(manifest))
        with self.assertRaisesRegex(SystemExit, "not the program that was built"):
            programs.unpack(self.out, COMMIT, self.fresh())

    def test_nothing_runs_without_verified_programs_or_a_match(self):
        with self.assertRaisesRegex(SystemExit, "run unpack first"):
            self.run_in(self.fresh())
        self.pack()
        with self.assertRaisesRegex(SystemExit, "no such package"):
            self.run_in(self.built, package=("archivefs-gui",))
        with self.assertRaisesRegex(SystemExit, "no test program matches"):
            self.run_in(self.built, test="absent")

    def test_an_unfinished_build_is_refused(self):
        with self.assertRaisesRegex(SystemExit, "finished build"):
            self.pack(finished=False)


if __name__ == "__main__":
    unittest.main()
