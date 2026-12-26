#!/usr/bin/env python3
"""Tests for the Clippy warning ratchet and the CI conditions that run it."""
from __future__ import annotations

import json
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "clippy_ratchet.py"
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"


def warning(code: str, file: str, line: int, message: str) -> str:
    return json.dumps({"reason": "compiler-message", "message": {
        "level": "warning", "message": message, "code": {"code": code},
        "spans": [{"is_primary": True, "file_name": file, "line_start": line, "column_start": 5}]}})


DEAD = ("dead_code", "src/a.rs", "constant `X` is never used")
COLLAPSE = ("clippy::collapsible_if", "src/b.rs", "this `if` statement can be collapsed")


def job_block(workflow: str, job: str) -> str:
    """The text of one top-level job, by its two-space-indented key."""
    match = re.search(rf"^  {re.escape(job)}:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)", workflow, re.M | re.S)
    if match is None:
        raise AssertionError(f"job {job} not found in {WORKFLOW}")
    return match.group(1)


class RatchetTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="emuwiz-clippy-ratchet-")
        self.root = pathlib.Path(self.tmp.name)
        self.baseline = self.root / "baseline"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def clippy(self, *lines: str) -> pathlib.Path:
        path = self.root / f"clippy{len(list(self.root.iterdir()))}.json"
        path.write_text("\n".join([*lines, '{"reason":"build-finished","success":true}']) + "\n")
        return path

    def run_tool(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), *map(str, args)],
                              capture_output=True, text=True, check=False)

    def initial(self, *lines: str) -> None:
        result = self.run_tool("write", self.clippy(*lines), self.baseline, "--initial")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_baseline_warnings_pass_even_when_lines_move(self) -> None:
        self.initial(warning(*DEAD[:2], 10, DEAD[2]), warning(*COLLAPSE[:2], 20, COLLAPSE[2]))
        moved = self.clippy(warning(*DEAD[:2], 99, DEAD[2]), warning(*COLLAPSE[:2], 120, COLLAPSE[2]))
        result = self.run_tool("check", moved, self.baseline)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Clippy warnings: 2 (baseline 2)", result.stdout)

    def test_duplicate_reports_of_one_warning_count_once(self) -> None:
        self.initial(warning(*DEAD[:2], 10, DEAD[2]))
        twice = self.clippy(warning(*DEAD[:2], 10, DEAD[2]), warning(*DEAD[:2], 10, DEAD[2]))
        self.assertEqual(self.run_tool("count", twice).stdout.strip(), "1")
        self.assertEqual(self.run_tool("check", twice, self.baseline).returncode, 0)

    def test_a_new_warning_fails_and_is_named(self) -> None:
        self.initial(warning(*DEAD[:2], 10, DEAD[2]))
        result = self.run_tool("check", self.clippy(
            warning(*DEAD[:2], 10, DEAD[2]), warning(*COLLAPSE[:2], 20, COLLAPSE[2])), self.baseline)
        self.assertEqual(result.returncode, 1)
        self.assertIn("src/b.rs: [clippy::collapsible_if]", result.stderr)

    def test_a_new_warning_fails_even_when_another_was_fixed(self) -> None:
        # The old count-only ratchet accepted this swap.
        self.initial(warning(*DEAD[:2], 10, DEAD[2]))
        result = self.run_tool("check", self.clippy(warning(*COLLAPSE[:2], 20, COLLAPSE[2])), self.baseline)
        self.assertEqual(result.returncode, 1)
        self.assertIn("Clippy warnings: 1 (baseline 1)", result.stdout)

    def test_another_copy_of_a_baseline_warning_fails(self) -> None:
        self.initial(warning(*DEAD[:2], 10, DEAD[2]))
        result = self.run_tool("check", self.clippy(
            warning(*DEAD[:2], 10, DEAD[2]), warning(*DEAD[:2], 30, DEAD[2])), self.baseline)
        self.assertEqual(result.returncode, 1)

    def test_fixed_warnings_pass_and_write_lowers_the_baseline(self) -> None:
        self.initial(warning(*DEAD[:2], 10, DEAD[2]), warning(*COLLAPSE[:2], 20, COLLAPSE[2]))
        fixed = self.clippy(warning(*DEAD[:2], 10, DEAD[2]))
        result = self.run_tool("check", fixed, self.baseline)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 baseline warning(s) fixed", result.stdout)
        self.assertEqual(self.run_tool("write", fixed, self.baseline).returncode, 0)
        self.assertEqual(self.run_tool("check", self.clippy(
            warning(*DEAD[:2], 10, DEAD[2]), warning(*COLLAPSE[:2], 20, COLLAPSE[2])), self.baseline).returncode, 1)

    def test_write_refuses_to_add_warnings(self) -> None:
        self.initial(warning(*DEAD[:2], 10, DEAD[2]))
        before = self.baseline.read_text()
        result = self.run_tool("write", self.clippy(
            warning(*DEAD[:2], 10, DEAD[2]), warning(*COLLAPSE[:2], 20, COLLAPSE[2])), self.baseline)
        self.assertEqual(result.returncode, 1)
        self.assertIn("refusing to add", result.stderr)
        self.assertEqual(self.baseline.read_text(), before)

    def test_initial_refuses_to_replace_an_existing_baseline(self) -> None:
        self.initial(warning(*DEAD[:2], 10, DEAD[2]))
        result = self.run_tool("write", self.clippy(warning(*COLLAPSE[:2], 20, COLLAPSE[2])),
                               self.baseline, "--initial")
        self.assertEqual(result.returncode, 1)

    def test_non_warning_messages_are_ignored(self) -> None:
        note = json.loads(warning(*DEAD[:2], 10, DEAD[2]))
        note["message"]["level"] = "note"
        self.assertEqual(self.run_tool("count", self.clippy(json.dumps(note), "not json")).stdout.strip(), "0")

    def baseline_entry(self, code: str, file: str, message: str) -> None:
        self.baseline.write_text(json.dumps([code, file, message]) + "\n", encoding="utf-8")

    def test_ci_and_local_rust_source_paths_are_one_warning(self) -> None:
        # CI remaps the standard library to /rustc/<commit>/; a machine with the
        # rust-src component reports the real toolchain path for the same file.
        ci = "/rustc/8bab26f4f68e0e26f0bb7960be334d5b520ea452/library/core/src/macros/mod.rs"
        local = ("/home/dev/.rustup/toolchains/1.97.1-x86_64-unknown-linux-gnu"
                 "/lib/rustlib/src/rust/library/core/src/macros/mod.rs")
        code, message = "clippy::cloned_ref_to_slice_refs", "unnecessary use of `clone` to create a slice from a reference"
        for recorded, reported in ((ci, local), (local, ci), (ci, ci.replace("8bab26f4", "0123abcd"))):
            with self.subTest(recorded=recorded, reported=reported):
                self.baseline_entry(code, recorded, message)
                result = self.run_tool("check", self.clippy(warning(code, reported, 7, message)), self.baseline)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_new_warning_in_rust_source_still_fails(self) -> None:
        ci = "/rustc/8bab26f4f68e0e26f0bb7960be334d5b520ea452/library/core/src/macros/mod.rs"
        local = "/opt/rust/lib/rustlib/src/rust/library/alloc/src/vec/mod.rs"
        self.baseline_entry("clippy::cloned_ref_to_slice_refs", ci, "unnecessary use of `clone`")
        for code, file, message in (
            ("clippy::cloned_ref_to_slice_refs", local, "unnecessary use of `clone`"),  # other library file
            ("clippy::needless_borrow", ci, "unnecessary use of `clone`"),  # other lint, same file
            ("clippy::cloned_ref_to_slice_refs", ci, "a different message"),  # other message
        ):
            with self.subTest(code=code, file=file, message=message):
                result = self.run_tool("check", self.clippy(warning(code, file, 3, message)), self.baseline)
                self.assertEqual(result.returncode, 1, result.stdout)

    def test_workspace_paths_are_not_rewritten(self) -> None:
        # Only standard-library source paths are canonicalised; a workspace file whose
        # path merely contains "library/" keeps its own identity.
        self.baseline_entry(*COLLAPSE)
        for file in ("crates/x/library/src/b.rs", "/rustc/not-a-commit/library/src/b.rs"):
            with self.subTest(file=file):
                result = self.run_tool("check", self.clippy(warning(COLLAPSE[0], file, 3, COLLAPSE[2])), self.baseline)
                self.assertEqual(result.returncode, 1, result.stdout)

    def test_a_failed_build_names_its_compiler_errors(self) -> None:
        def error(code: str, file: str, line: int, message: str) -> str:
            return json.dumps({"reason": "compiler-message", "message": {
                "level": "error", "message": message, "code": {"code": code} if code else None,
                "spans": [{"is_primary": True, "file_name": file, "line_start": line, "column_start": 9}]}})
        summary = json.dumps({"reason": "compiler-message", "message": {
            "level": "error", "message": "aborting due to 1 previous error", "code": None, "spans": []}})
        many = [error("E0425", f"src/m{n}.rs", n, "cannot find value `x` in this scope") for n in range(45)]
        result = self.run_tool("errors", self.clippy(
            warning(*DEAD[:2], 3, DEAD[2]),
            error("E0308", "crates/a/src/lib.rs", 12, "mismatched types"),
            error("E0308", "crates/a/src/lib.rs", 12, "mismatched types"),  # same error, other target
            error("", "crates/b/src/x.rs", 4, "expected one of `;` or `}`"),
            summary, *many))
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stderr.splitlines()
        self.assertEqual(lines[:4], [
            "error[E0308]: mismatched types", "  --> crates/a/src/lib.rs:12:9",
            "error: expected one of `;` or `}`", "  --> crates/b/src/x.rs:4:9"])
        self.assertEqual(sum(line.startswith("error") for line in lines), 40)
        self.assertEqual(lines[-1], "... and 7 more compiler error(s)")
        self.assertNotIn("never used", result.stderr)  # warnings are not errors
        self.assertNotIn("aborting", result.stderr)  # a summary without a place

    def test_the_shell_script_prints_errors_and_keeps_clippys_exit_code(self) -> None:
        fake = self.root / "fake-cargo"
        failing = json.dumps({"reason": "compiler-message", "message": {
            "level": "error", "message": "cannot find value `nope` in this scope", "code": {"code": "E0425"},
            "spans": [{"is_primary": True, "file_name": "crates/x/src/lib.rs", "line_start": 7, "column_start": 5}]}})
        fake.write_text(f"#!/bin/sh\necho '{failing}'\nexit 101\n")
        fake.chmod(0o755)
        result = subprocess.run(["bash", str(ROOT / "scripts" / "clippy-ratchet.sh")],
                                env={"CARGO": str(fake), "PATH": "/usr/bin:/bin"},
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 101, result.stderr)
        self.assertIn("error[E0425]: cannot find value `nope` in this scope\n  --> crates/x/src/lib.rs:7:5",
                      result.stderr)

    def test_the_committed_baseline_is_well_formed(self) -> None:
        result = self.run_tool("check", self.clippy(), ROOT / ".github" / "clippy-warning-baseline")
        self.assertEqual(result.returncode, 0, result.stderr)


DRAFT_ONLY_IF = "    if: ${{ github.event_name != 'pull_request' || !github.event.pull_request.draft }}\n"
# The same, and also skipped where only documentation changed.
CODE_IF = ("    if: ${{ needs.classify.outputs.tier != 'docs' && (github.event_name != 'pull_request' "
           "|| !github.event.pull_request.draft) }}\n")


class WorkflowConditionTests(unittest.TestCase):
    workflow = WORKFLOW.read_text(encoding="utf-8")

    def test_ci_runs_on_every_pull_request_and_on_main(self) -> None:
        trigger = re.search(r"^on:\n(.*?)(?=^\S)", self.workflow, re.M | re.S).group(1)
        self.assertRegex(trigger, r"(?m)^  pull_request:\s*$")
        # The only filter is the base branch: pull requests into main run CI here; development pull requests into
        # integration or stacked branches are tested on GitLab (owner 2026-12-17). No path filter, so every change to main is checked.
        self.assertRegex(trigger, r"(?m)^  pull_request:\n(    #[^\n]*\n)*    branches: \[main\]\n(    #[^\n]*\n)*    types: \[opened, synchronize, reopened, ready_for_review\]\n")
        self.assertNotRegex(trigger, r"(?m)^  pull_request:\n(    #[^\n]*\n)*(    branches: \[main\]\n(    #[^\n]*\n)*)?    (paths|branches-ignore|paths-ignore):")
        self.assertRegex(trigger, r"(?m)^  push:\n    branches:\n      - main$")

    def test_clippy_ratchet_is_not_gated_on_tier_or_event(self) -> None:
        clippy = job_block(self.workflow, "clippy")
        # Only a draft pull request or a documentation-only one skips it.
        self.assertEqual(len(re.findall(r"(?m)^    if:", clippy)), 1)
        self.assertIn(CODE_IF, clippy)
        self.assertEqual(clippy.count("tier"), 1)
        self.assertIn("run: scripts/clippy-ratchet.sh", clippy)
        self.assertIn("scripts/test_clippy_ratchet.py", clippy)
        # Without test-support or debug assertions, on every pull request: not
        # every tier builds a release.
        self.assertIn("run: cargo check --workspace --release --locked", clippy)

    def test_full_workspace_tests_stay_tier_gated(self) -> None:
        validation = job_block(self.workflow, "validation")
        self.assertIn("CI_TIER: ${{ needs.classify.outputs.tier }}", validation)
        # The tier picks the packages (only full runs the whole workspace) and the
        # shard picks the tests; scripts/test_ci_test_shards.py proves the partition.
        self.assertEqual(validation.count("source scripts/ci-test-shard-args.sh"), 2)
        # The shards compile nothing: they run the programs built once from this commit.
        self.assertEqual(validation.count("cargo test "), 0)
        self.assertIn('"${programs[@]}" "${packages[@]}" -- "${selection[@]}"', validation)
        self.assertIn("cargo test --workspace --locked --no-run", job_block(self.workflow, "test-programs"))
        self.assertIn('-- --list "${selection[@]}" > "$lists/$SHARD.selected"', validation)
        self.assertEqual(len(re.findall(r"(?m)^    if:", validation)), 1)
        self.assertIn(CODE_IF, validation)
        self.assertIn("fail-fast: false", validation)
        self.assertIn('shards=$(python3 -I scripts/ci_test_shards.py shards "$tier")',
                      job_block(self.workflow, "classify"))
        # Every tier's tests run on the qualified ext4 TMPDIR (tmpfs /tmp on
        # ubuntu-26.04 cannot host ext4-only publication).
        ext4 = re.search(r"(?ms)^      - name: Create qualified disposable ext4.*?(?=^      - )", validation).group(0)
        self.assertNotRegex(ext4, r"(?m)^        if:")
        self.assertIn('echo "TMPDIR=$mnt" >> "$GITHUB_ENV"', ext4)
        # The packaged programs' identity is checked wherever the workspace is built.
        identity = re.search(r"(?ms)^      - name: The built programs report.*?(?=^      - )", validation).group(0)
        self.assertIn("if: matrix.shard == 'rest' && (needs.classify.outputs.tier == 'code' || "
                      "needs.classify.outputs.tier == 'full')", identity)
        self.assertIn("run: scripts/check-version-consistency.sh --binary-dir target/debug", identity)
        for job in ["install-script-tests", "maintenance-script-tests", "release-artifact", "verify-artifact", "reproducibility-build",
                    "reproducibility"]:
            with self.subTest(job=job):
                self.assertIn("if: ${{ (needs.classify.outputs.tier == 'full' || github.event_name != 'pull_request') && "
                              "(github.event_name != 'pull_request' || !github.event.pull_request.draft) }}",
                              job_block(self.workflow, job))

    def test_shard_coverage_is_checked_from_every_shards_enumeration(self) -> None:
        coverage = job_block(self.workflow, "test-shard-coverage")
        self.assertIn("needs: [classify, validation]", coverage)
        self.assertIn("if: ${{ (!cancelled() && needs.classify.result == 'success' && needs.classify.outputs.tier != 'docs') && "
                      "(github.event_name != 'pull_request' || !github.event.pull_request.draft) }}", coverage)
        self.assertIn("python3 -B scripts/test_ci_test_shards.py", coverage)
        self.assertIn('python3 -I scripts/ci_test_shards.py check "$RUNNER_TEMP/test-shard-lists"', coverage)
        self.assertIn("SHARDS: ${{ needs.classify.outputs.shards }}", coverage)

    def test_maintenance_safety_tests_run_with_real_root_on_the_supported_python(self) -> None:
        job = job_block(self.workflow, "maintenance-script-tests")
        self.assertIn("runs-on: ubuntu-24.04", job)
        self.assertIn("run: scripts/ci-maintenance-tests.sh", job)
        self.assertNotIn("continue-on-error", job)
        script = (ROOT / "scripts" / "ci-maintenance-tests.sh").read_text(encoding="utf-8")
        self.assertIn("for test in scripts/test_emuwiz_*.py; do", script)  # a glob: new files are included
        self.assertIn("sudo -n true ||", script)
        self.assertIn("grep -qx 'OK (skipped=1)'", script)
        self.assertNotIn("EMUWIZ_TEST_SYSTEMD=", script)
        # Changing any of these tests or tools must select the tier that runs them.
        for path in ("scripts/emuwiz-cargo-retire", "scripts/test_emuwiz_cargo_retire.py",
                     "scripts/ci-maintenance-tests.sh", ".github/workflows/ci.yml"):
            tier = subprocess.run(["bash", str(ROOT / "scripts" / "classify-ci-changes.sh"), path],
                                  capture_output=True, text=True, check=True).stdout.strip()
            self.assertEqual(tier, "full", path)

    def test_reproducibility_builds_twice_independently_and_compares_bytes(self) -> None:
        build = job_block(self.workflow, "reproducibility-build")
        self.assertIn("run: [1, 2]", build)
        self.assertIn('scripts/compare-release-builds.sh --run ${{ matrix.run }} --output-dir', build)
        self.assertNotIn("rust-cache", build)  # clean builds only
        # Independent of the audit (it gives them nothing); the gate and the
        # canonical candidate keep requiring it.
        self.assertIn("    needs: [classify]\n", build)
        compare = job_block(self.workflow, "reproducibility")
        self.assertIn("needs: [classify, reproducibility-build]", compare)
        self.assertIn('scripts/compare-release-builds.sh --archives "${first[0]}" "${second[0]}"', compare)
        self.assertIn("scripts/release/test_release_reproducibility.py", compare)

    def test_release_artifact_does_not_wait_for_installer_tests(self) -> None:
        release = job_block(self.workflow, "release-artifact")
        self.assertIn("needs: [classify, security]", release)
        self.assertNotIn("install-script-tests", re.search(r"(?m)^    needs:.*$", release).group(0))


if __name__ == "__main__":
    unittest.main()
