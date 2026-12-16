#!/usr/bin/env python3
"""Tests for scripts/classify-ci-changes.sh.

The code tier (every code check, no packaging jobs) is only for changes made
entirely of Rust below core, gui or cli src/ and tests/, and never for a file
that a packaging, installer or reproducibility check depends on.

The navigation-only exception must stay narrow: an exact path list, each file
holding nothing but egui, routes and card definitions. Real patch, write,
rollback and preservation code keeps the whole workspace's tests.
"""
from __future__ import annotations

import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "classify-ci-changes.sh"
GUI = "crates/archivefs-gui/src/gui_v2"

# The only imports a navigation-only file may have.
ALLOWED_USES = {
    "use eframe::egui;",
    "use super::nav_groups::NavIcon;",
    "use super::routes::{Route, Section, ToolPage};",
    "use super::whats_new::{Card, grid};",
    "use super::*;",
}
# Anything that could reach files, processes, the core crate or unsafe code.
FORBIDDEN = re.compile(r"\b(std|crate|archivefs_core|libc|nix|tokio|unsafe|extern)\b|::fs\b|File\b|Command\b")


def tier(*paths: str) -> str:
    return subprocess.run(["bash", str(SCRIPT), *paths], capture_output=True, text=True,
                          check=True).stdout.strip()


def listed_paths(array: str) -> list[str]:
    text = SCRIPT.read_text(encoding="utf-8")
    block = re.search(rf"(?ms)^{array}=\(\n(.*?)^\)", text)
    assert block, f"{array} array not found"
    return [line.strip() for line in block.group(1).splitlines()
            if line.strip() and not line.strip().startswith("#")]


def navigation_only() -> list[str]:
    return listed_paths("NAVIGATION_ONLY")


def tracked(*pathspecs: str) -> list[str]:
    out = subprocess.run(["git", "ls-files", "-z", "--", *pathspecs], cwd=ROOT, capture_output=True,
                         text=True, check=True).stdout
    return [path for path in out.split("\0") if path]


def code_lines(text: str) -> list[str]:
    """Non-comment lines with string literals removed."""
    out = []
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("//"):
            continue
        out.append(re.sub(r'"(?:[^"\\]|\\.)*"', '""', line))
    return out


class NavigationOnlyException(unittest.TestCase):
    def test_pr_855_files_are_gui_tier(self) -> None:
        files = [f"{GUI}/{name}" for name in (
            "mods_patches.rs", "pages.rs", "research_centre.rs", "rosetta_hub.rs",
            "rosetta_tests.rs", "whats_new.rs")]
        self.assertEqual(tier(*files), "gui")
        self.assertEqual(tier(f"{GUI}/mods_patches.rs"), "gui")

    def test_exception_does_not_hide_core_or_risky_files(self) -> None:
        nav = f"{GUI}/mods_patches.rs"
        self.assertEqual(tier(nav, "crates/archivefs-core/src/lib.rs"), "code")
        self.assertEqual(tier(nav, f"{GUI}/patch_apply.rs"), "code")
        self.assertEqual(tier(nav, "scripts/classify-ci-changes.sh"), "full")

    def test_only_exact_paths_match(self) -> None:
        for path in (
            f"{GUI}/mods_patches_apply.rs",
            f"{GUI}/Mods_Patches.rs",
            f"{GUI}/sub/mods_patches.rs",
            "crates/archivefs-core/src/mods_patches.rs",
        ):
            self.assertEqual(tier(path), "code", path)
        for path in (
            f"{GUI}/mods_patches.rs.orig",
            f"./{GUI}/mods_patches.rs",
            f"{GUI}/../../../archivefs-core/src/mods_patches.rs",
        ):
            self.assertEqual(tier(path), "full", path)

    def test_risk_rules_still_select_the_whole_workspace(self) -> None:
        for path in (
            "crates/archivefs-core/src/standalone_patch.rs",
            "crates/archivefs-core/src/saturn_patch_readiness.rs",
            f"{GUI}/hex_workshop/patch_export.rs",
            "crates/archivefs-core/src/repair/link_repair.rs",
            "crates/archivefs-core/src/dat/rename_apply/writer_gate/confinement.rs",
        ):
            self.assertEqual(tier(path), "code", path)
        self.assertEqual(tier("docs/ANYTHING.md"), "docs")
        self.assertEqual(tier("docs/research/install-notes.md", "AGENTS.md"), "docs")
        self.assertEqual(tier("docs/qa/job41/before.png", "docs/qa/job41/after.jpg"), "docs")
        self.assertEqual(tier("docs/qa/job41/before.png", f"{GUI}/pages.rs"), "code")
        self.assertEqual(tier("docs/qa/job41/tool.sh"), "full")
        # A document a Rust source includes, and the files the version check reads, are not "docs".
        for path in ("docs/GAME_RECOVERY_ENGINE.md", "README.md", "CHANGELOG.md", "docs/../install.sh"):
            self.assertEqual(tier(path), "full", path)
        self.assertEqual(tier("docs/ANYTHING.md", f"{GUI}/pages.rs"), "code")
        self.assertEqual(tier("crates/archivefs-gui/assets/hero.jpg"), "code")
        self.assertEqual(tier(f"{GUI}/pages.rs"), "gui")
        self.assertEqual(tier("crates/archivefs-core/src/game_identity.rs"), "core")

    def test_integration_tests_select_their_own_crates_tier(self) -> None:
        self.assertEqual(tier("crates/archivefs-core/tests/save_centre_cards.rs"), "core")
        self.assertEqual(tier("crates/archivefs-gui/tests/ui_smoke.rs"), "gui")
        self.assertEqual(tier("crates/archivefs-core/tests/save_centre_cards.rs", f"{GUI}/pages.rs"), "code")
        self.assertEqual(tier("crates/archivefs-core/tests/rename_apply_faults.rs"), "code")
        self.assertEqual(tier("crates/archivefs-cli/tests/r2_blue.rs"), "code")
        self.assertEqual(tier("crates/archivefs-core/tests/fixtures/catalogue_faults.c"), "full")

    def test_listed_files_hold_only_navigation_cards(self) -> None:
        listed = navigation_only()
        self.assertTrue(listed)
        for rel in listed:
            self.assertTrue(rel.startswith(f"{GUI}/") and rel.endswith(".rs"), rel)
            path = ROOT / rel
            self.assertTrue(path.is_file(), f"{rel} is listed but missing")
            lines = code_lines(path.read_text(encoding="utf-8"))
            uses = {line.strip() for line in lines if line.strip().startswith("use ")}
            self.assertLessEqual(uses, ALLOWED_USES, f"{rel} imports {sorted(uses - ALLOWED_USES)}")
            for number, line in enumerate(lines, 1):
                self.assertIsNone(FORBIDDEN.search(line), f"{rel}:{number}: {line.strip()}")

    def test_guard_rejects_a_file_that_gains_file_access(self) -> None:
        bad = 'use std::fs;\nfn f() { std::fs::write("x", b"y").unwrap(); }\n'
        lines = code_lines(bad)
        self.assertTrue(any(FORBIDDEN.search(line) for line in lines))
        self.assertTrue({l.strip() for l in lines if l.strip().startswith("use ")} - ALLOWED_USES)
        # Words inside string literals and comments do not count.
        ok = '// std::fs is never used\nconst LINE: &str = "Apply a patch with std::fs";\n'
        self.assertFalse(any(FORBIDDEN.search(line) for line in code_lines(ok)))


class CodeTier(unittest.TestCase):
    CORE = "crates/archivefs-core/src/game_identity.rs"
    RISKY = "crates/archivefs-core/src/repair/link_repair.rs"
    PAGE = f"{GUI}/pages.rs"
    CLI = "crates/archivefs-cli/src/cheat_finder.rs"

    def test_rust_source_and_tests_of_the_three_crates(self) -> None:
        for paths in ((self.CORE, self.PAGE), (self.CLI,), (self.CLI, self.CORE), (self.RISKY,), (self.PAGE, self.RISKY),
                      ("crates/archivefs-gui/tests/ui_smoke.rs", self.CLI, self.RISKY)):
            self.assertEqual(tier(*paths), "code", paths)
        # One crate's ordinary Rust keeps its smaller tier.
        self.assertEqual(tier(self.CORE), "core")
        self.assertEqual(tier(self.PAGE), "gui")

    def test_anything_else_is_full_wherever_it_stands_in_the_list(self) -> None:
        for other in (
            "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml", "install.sh", "README.md",
            "CHANGELOG.md", "config.toml.example", "LICENSE", "unknown", "new-folder/file.rs", "build.rs", "src/lib.rs",
            ".github/workflows/ci.yml", ".github/clippy-warning-baseline", "scripts/ci_gate.py", "scripts/build-release.sh",
            "scripts/release/package_release.py", "tests/test_install.sh", "packaging/x.desktop", "tools/rosetta/rosetta_job.py",
            "third_party/nod-1.4.4/src/lib.rs", "docs/GAME_RECOVERY_ENGINE.md",
            "crates/archivefs-core/Cargo.toml", "crates/archivefs-core/build.rs", "crates/archivefs-core/examples/dat_probe.rs",
            "crates/archivefs-core/benches/x.rs", "crates/archivefs-memscan/src/lib.rs", "crates/archivefs-new/src/lib.rs",
            "crates/archivefs-core/src/migrations/0031_installed_games.sql", "crates/archivefs-core/src/sram_provenance/observer.c",
            "crates/archivefs-gui/assets/logo.svg", "crates/archivefs-gui/src/page.rs.bak", "crates/archivefs-gui/src/rs",
        ):
            for base in ((self.CORE, self.PAGE), (self.RISKY,), (self.PAGE,), (self.CLI,)):
                with self.subTest(other=other, base=base):
                    self.assertEqual(tier(*base, other), "full")
                    self.assertEqual(tier(other, *base), "full")

    def test_odd_paths_are_full(self) -> None:
        for path in ("", "/", "crates/archivefs-core/src/../../../install.rs", "/crates/archivefs-cli/src/a.rs",
                     "crates/archivefs-cli/src//a.rs", "crates/archivefs-cli/src/.rs", "crates/archivefs-cli/src/a b.rs",
                     "crates/archivefs-cli/src/a.rs\ninstall.sh", "install.sh\ncrates/archivefs-cli/src/a.rs",
                     "crates/archivefs-cli/src/$(id).rs", "x/crates/archivefs-cli/src/a.rs", "crates/archivefs-cli/src/a.RS"):
            with self.subTest(path=path):
                self.assertEqual(tier(path), "full")
                self.assertEqual(tier(self.RISKY, path), "full")

    def test_no_paths_is_an_error_not_a_tier(self) -> None:
        result = subprocess.run(["bash", str(SCRIPT)], capture_output=True, text=True, check=False)
        self.assertEqual((result.returncode, result.stdout), (2, ""))

    def test_the_workflow_lists_both_sides_of_a_rename(self) -> None:
        workflow = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        self.assertIn('git diff --no-renames --name-only -z "$BASE_SHA...$HEAD_SHA"', workflow)


class PackagingSources(unittest.TestCase):
    """The full-tier list must name every Rust file the skipped jobs depend on."""

    # Files that name Rust paths but belong to no packaging, installer or
    # maintenance job: code checks, notifications and developer tools.
    NOT_PACKAGING = {
        "scripts/classify-ci-changes.sh", "scripts/test_classify_ci_changes.py",  # this tier itself
        "scripts/codeql-rust-relevant.sh", "scripts/codeql-pr-languages.sh",  # self-test cases
        "scripts/codeql_release_baseline.json",  # names source files only as CodeQL result locations
        "scripts/ci-notify.test.cjs",  # classifier examples
        "scripts/check-main-rs-boundary.sh",  # runs on every pull request
        "scripts/task-preflight.sh", "scripts/qa/gui_shots.py",  # developer tools, not in CI
    }
    RUST_PATH = re.compile(r"crates/archivefs-(?:core|gui|cli)/(?:src|tests)/[\w/-]+\.rs")
    # Compile-time values every build of one commit shares, or only tests use.
    ORDINARY_ENV = {"CARGO_PKG_VERSION", "CARGO_MANIFEST_DIR", "CARGO"}

    def setUp(self) -> None:
        self.listed = listed_paths("PACKAGING_SOURCES")

    def test_every_listed_file_exists_and_is_never_on_the_code_tier(self) -> None:
        self.assertTrue(self.listed)
        for path in self.listed:
            with self.subTest(path=path):
                self.assertTrue((ROOT / path).is_file(), "listed but missing: follow the rename")
                self.assertEqual(tier(path, CodeTier.CORE, CodeTier.PAGE), "full")
                self.assertEqual(tier(CodeTier.RISKY, path), "full")

    def test_every_program_entry_point_is_listed(self) -> None:
        programs = {path for path in tracked("crates/*/src/main.rs", "crates/*/src/bin/*")
                    if not path.startswith("crates/archivefs-memscan/")}
        self.assertTrue(programs)
        self.assertLessEqual(programs, set(self.listed))

    def test_every_rust_file_named_by_a_script_or_installer_test_is_listed(self) -> None:
        named = {}
        for source in tracked("install.sh", "scripts", "tests", "packaging"):
            if source in self.NOT_PACKAGING or source.endswith(".md") or not (ROOT / source).is_file():
                continue
            for path in self.RUST_PATH.findall((ROOT / source).read_text(encoding="utf-8", errors="replace")):
                named.setdefault(path, source)
        self.assertIn("crates/archivefs-core/src/database.rs", named)  # the search finds what it must
        self.assertEqual({path: source for path, source in named.items() if path not in self.listed}, {})

    def test_every_file_with_a_hook_refused_in_shipped_binaries_is_listed(self) -> None:
        package = (ROOT / "scripts" / "release" / "package_release.py").read_text(encoding="utf-8")
        markers = re.findall(r'b"([^"]+)"', re.search(r"(?m)^TEST_ONLY_HOOK_MARKERS = \((.*)\)$", package).group(1))
        self.assertTrue(markers)
        for marker in markers:
            holders = {path for path in tracked("crates/*.rs")
                       if marker in (ROOT / path).read_text(encoding="utf-8")}
            self.assertTrue(holders, marker)
            self.assertLessEqual(holders, set(self.listed), marker)

    def test_every_file_that_embeds_build_output_is_listed(self) -> None:
        holders = set()
        for path in tracked("crates/archivefs-core/src", "crates/archivefs-gui/src", "crates/archivefs-cli/src"):
            if not path.endswith(".rs"):
                continue
            text = (ROOT / path).read_text(encoding="utf-8")
            if set(re.findall(r'\b(?:option_)?env!\(\s*"(\w+)"', text)) - self.ORDINARY_ENV:
                holders.add(path)
        self.assertIn("crates/archivefs-core/src/sram_provenance/capture.rs", holders)
        self.assertLessEqual(holders, set(self.listed))


if __name__ == "__main__":
    unittest.main()
