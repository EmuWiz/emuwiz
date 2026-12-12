#!/usr/bin/env python3
"""Tests for scripts/classify-ci-changes.sh.

The navigation-only exception must stay narrow: an exact path list, each file
holding nothing but egui, routes and card definitions. Real patch, write,
rollback and preservation code keeps full validation.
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


def navigation_only() -> list[str]:
    text = SCRIPT.read_text(encoding="utf-8")
    block = re.search(r"(?ms)^NAVIGATION_ONLY=\(\n(.*?)^\)", text)
    assert block, "NAVIGATION_ONLY array not found"
    return [line.strip() for line in block.group(1).splitlines() if line.strip()]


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
        self.assertEqual(tier(nav, "crates/archivefs-core/src/lib.rs"), "full")
        self.assertEqual(tier(nav, f"{GUI}/patch_apply.rs"), "full")
        self.assertEqual(tier(nav, "scripts/classify-ci-changes.sh"), "full")

    def test_only_exact_paths_match(self) -> None:
        for path in (
            f"{GUI}/mods_patches_apply.rs",
            f"{GUI}/Mods_Patches.rs",
            f"{GUI}/mods_patches.rs.orig",
            f"{GUI}/sub/mods_patches.rs",
            "crates/archivefs-core/src/mods_patches.rs",
            f"./{GUI}/mods_patches.rs",
            f"{GUI}/../../../archivefs-core/src/mods_patches.rs",
        ):
            self.assertEqual(tier(path), "full", path)

    def test_risk_rules_still_select_full(self) -> None:
        for path in (
            "crates/archivefs-core/src/standalone_patch.rs",
            "crates/archivefs-core/src/saturn_patch_readiness.rs",
            f"{GUI}/hex_workshop/patch_export.rs",
            "crates/archivefs-core/src/repair/link_repair.rs",
            "crates/archivefs-core/src/dat/rename_apply/writer_gate/confinement.rs",
            "docs/ANYTHING.md",
        ):
            self.assertEqual(tier(path), "full", path)
        self.assertEqual(tier(f"{GUI}/pages.rs"), "gui")
        self.assertEqual(tier("crates/archivefs-core/src/game_identity.rs"), "core")

    def test_integration_tests_select_their_own_crates_tier(self) -> None:
        self.assertEqual(tier("crates/archivefs-core/tests/save_centre_cards.rs"), "core")
        self.assertEqual(tier("crates/archivefs-gui/tests/ui_smoke.rs"), "gui")
        self.assertEqual(tier("crates/archivefs-core/tests/save_centre_cards.rs", f"{GUI}/pages.rs"), "full")
        for path in (
            "crates/archivefs-core/tests/rename_apply_faults.rs",
            "crates/archivefs-core/tests/fixtures/catalogue_faults.c",
            "crates/archivefs-cli/tests/r2_blue.rs",
        ):
            self.assertEqual(tier(path), "full", path)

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


if __name__ == "__main__":
    unittest.main()
