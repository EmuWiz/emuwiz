#!/usr/bin/env python3
"""Tests for scripts/ci_gate.py and for the CI gate job that runs it."""
from __future__ import annotations

import json
import os
import pathlib
import re
import subprocess
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "ci_gate.py"
WORKFLOW = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
sys.path.insert(0, str(SCRIPT.parent))
import ci_gate  # noqa: E402

REQUIRED = (*ci_gate.ALWAYS, *ci_gate.PULL_REQUEST_ONLY)
BAD = ("failure", "cancelled", None, "neutral", "timed_out", "")


def needs(tier: str | None = "full", event: str = "pull_request") -> dict:
    """Every job as it finishes on a healthy run of this tier and event."""
    jobs = {name: {"result": "success", "outputs": {}} for name in
            (*ci_gate.ALWAYS, *ci_gate.PULL_REQUEST_ONLY, *ci_gate.FULL_TIER)}
    jobs["classify"]["outputs"] = {"tier": tier, "shards": "[]"}
    if event != "pull_request":
        jobs["repository-guardrails"]["result"] = "skipped"
    if event == "pull_request" and tier in ("docs", "core", "gui", "code"):
        for name in (*ci_gate.FULL_TIER, *(ci_gate.DOCS_SKIPPABLE if tier == "docs" else ())):
            jobs[name]["result"] = "skipped"
    return jobs


class Decision(unittest.TestCase):
    def test_a_draft_pull_request_never_passes_the_gate(self) -> None:
        # The cheap draft run skips the heavy jobs; a skipped job counts as passed, so the gate must not.
        for tier in ci_gate.TIERS:
            for result in ("success", "skipped"):
                with self.subTest(tier=tier, heavy=result):
                    jobs = needs(tier)
                    for name in (*ci_gate.FULL_TIER, "validation", "clippy"):
                        jobs[name]["result"] = result
                    found = ci_gate.problems(jobs, "pull_request", draft=True)
                    self.assertEqual(len(found), 1)
                    self.assertIn("draft pull request", found[0])

    def test_draft_only_applies_to_pull_requests(self) -> None:
        self.assertEqual(ci_gate.problems(needs("full", "merge_group"), "merge_group", draft=True), [])
        self.assertEqual(ci_gate.problems(needs("full", "pull_request"), "pull_request", draft=False), [])

    def test_every_healthy_run_passes(self) -> None:
        for tier, event in (("full", "pull_request"), ("core", "pull_request"), ("gui", "pull_request"),
                            ("code", "pull_request"), ("docs", "pull_request"),
                            ("full", "push"), ("full", "workflow_dispatch"), ("full", "merge_group")):
            with self.subTest(tier=tier, event=event):
                self.assertEqual(ci_gate.problems(needs(tier, event), event), [])

    def test_a_required_job_that_does_not_succeed_fails_on_every_tier(self) -> None:
        for tier in ci_gate.TIERS:
            for name in REQUIRED:
                may_skip = tier == "docs" and name in ci_gate.DOCS_SKIPPABLE
                for result in (*BAD, *(() if may_skip else ("skipped",))):
                    with self.subTest(tier=tier, job=name, result=result):
                        jobs = needs(tier)
                        jobs[name]["result"] = result
                        self.assertTrue(ci_gate.problems(jobs, "pull_request"))

    def test_a_full_tier_job_failing_or_cancelled_fails_even_where_it_may_skip(self) -> None:
        for tier in ci_gate.TIERS:
            for name in ci_gate.FULL_TIER:
                for result in BAD:
                    with self.subTest(tier=tier, job=name, result=result):
                        jobs = needs(tier)
                        jobs[name]["result"] = result
                        self.assertTrue(ci_gate.problems(jobs, "pull_request"))

    def test_a_skip_is_refused_on_the_full_tier_and_off_pull_requests(self) -> None:
        for tier, event in (("full", "pull_request"), ("full", "push"), ("gui", "push"), ("core", "workflow_dispatch"),
                            ("code", "push"), ("code", "workflow_dispatch"), ("code", "merge_group")):
            for name in ci_gate.FULL_TIER:
                with self.subTest(tier=tier, event=event, job=name):
                    jobs = needs(tier, event)
                    jobs[name]["result"] = "skipped"
                    self.assertEqual(ci_gate.problems(jobs, event), [f"{name}: skipped"])

    def test_a_cascade_skip_after_a_failed_build_is_refused(self) -> None:
        jobs = needs("full")
        jobs["release-artifact"]["result"] = "failure"
        jobs["verify-artifact"]["result"] = "skipped"
        self.assertEqual(ci_gate.problems(jobs, "pull_request"),
                         ["release-artifact: failure", "verify-artifact: skipped"])

    def test_on_the_code_tier_only_the_packaging_jobs_may_skip(self) -> None:
        for name in {*ci_gate.ALWAYS, *ci_gate.PULL_REQUEST_ONLY, *ci_gate.FULL_TIER}:
            with self.subTest(job=name):
                jobs = needs("code")
                jobs[name]["result"] = "skipped"
                expected = [] if name in ci_gate.FULL_TIER else [f"{name}: skipped"]
                self.assertEqual(ci_gate.problems(jobs, "pull_request"), expected)

    def test_on_the_code_tier_a_skip_caused_by_a_failed_dependency_fails(self) -> None:
        # Each job some other job needs: its failure skips the dependants.
        for failed in ("classify", "security", "validation", "release-artifact", "reproducibility-build"):
            for result in ("failure", "cancelled"):
                with self.subTest(failed=failed, result=result):
                    jobs = needs("code")
                    jobs[failed]["result"] = result
                    self.assertIn(f"{failed}: {result}", ci_gate.problems(jobs, "pull_request"))

    def test_guardrails_may_only_skip_off_pull_requests(self) -> None:
        jobs = needs("full", "push")
        jobs["repository-guardrails"]["result"] = "success"
        self.assertTrue(ci_gate.problems(jobs, "push"))

    def test_a_failed_classification_fails_and_its_empty_tier_allows_no_skip(self) -> None:
        jobs = needs("gui")
        jobs["classify"] = {"result": "failure", "outputs": {}}
        found = ci_gate.problems(jobs, "pull_request")
        self.assertIn("unknown CI tier: None", found)
        self.assertIn("classify: failure", found)
        self.assertTrue(any("skipped" in item for item in found))

    def test_unknown_tier_event_or_job_set_fails(self) -> None:
        for tier in ("images", "", None):
            self.assertTrue(ci_gate.problems(needs(tier), "pull_request"))
        self.assertTrue(ci_gate.problems(needs(), "schedule"))
        extra = needs()
        extra["new-job"] = {"result": "success"}
        self.assertEqual(ci_gate.problems(extra, "pull_request"),
                         ["unexpected job not known to the gate: new-job"])
        missing = needs()
        del missing["security"]
        self.assertEqual(ci_gate.problems(missing, "pull_request"),
                         ["job missing from the gate's needs: security"])

    def test_only_documented_jobs_can_skip_on_a_fast_tier(self) -> None:
        self.assertEqual(ci_gate.FULL_TIER, (
            "install-script-tests", "maintenance-script-tests", "release-artifact", "verify-artifact",
            "artifact-rejection", "reproducibility-build", "reproducibility"))
        self.assertEqual(ci_gate.FAST_TIERS, ("core", "gui"))
        self.assertEqual(ci_gate.TIERS, ("docs", "core", "gui", "code", "full"))
        # A documentation-only skip never applies to pushes, merge groups or manual runs.
        for event in ("push", "merge_group", "workflow_dispatch"):
            jobs = needs("docs", event)
            jobs["validation"]["result"] = "skipped"
            self.assertIn("validation: skipped", ci_gate.problems(jobs, event))


class Command(unittest.TestCase):
    def run_gate(self, jobs: object, event: str = "pull_request") -> subprocess.CompletedProcess[str]:
        env = {**os.environ, "CI_GATE_NEEDS": json.dumps(jobs), "CI_GATE_EVENT": event}
        return subprocess.run([sys.executable, "-I", str(SCRIPT)], env=env, capture_output=True, text=True, check=False)

    def test_exit_status_and_named_cause(self) -> None:
        self.assertEqual(self.run_gate(needs("gui")).returncode, 0)
        jobs = needs("gui")
        jobs["validation"]["result"] = "cancelled"
        result = self.run_gate(jobs)
        self.assertEqual(result.returncode, 1)
        self.assertIn("::error title=CI gate::validation: cancelled", result.stdout)

    def test_unreadable_input_fails(self) -> None:
        env = {**os.environ, "CI_GATE_NEEDS": "not json", "CI_GATE_EVENT": "push"}
        result = subprocess.run([sys.executable, "-I", str(SCRIPT)], env=env, capture_output=True, text=True, check=False)
        self.assertNotEqual(result.returncode, 0)


def workflow_jobs(workflow: str) -> dict[str, str]:
    """Each job id under `jobs:` with its body. Any two-space key is a job,
    whatever its characters (ids may use _ and capitals) or trailing comment,
    so a new job cannot hide inside the previous job's body."""
    body = workflow[workflow.index("\njobs:\n"):]
    parts = re.split(r"(?m)^  ([^\s#:][^:\n]*):[ \t]*(?:#[^\n]*)?\n", body)
    return dict(zip(parts[1::2], parts[2::2]))


class Workflow(unittest.TestCase):
    def jobs(self) -> dict[str, str]:
        return workflow_jobs(WORKFLOW)

    def test_every_job_id_form_is_found(self) -> None:
        for job_id, after in (("new-job", ""), ("new_job", ""), ("NewJob", ""), ("new-job", "  # a comment")):
            with self.subTest(job_id=job_id, after=after):
                job = f"\n  {job_id}:{after}\n    runs-on: ubuntu-latest\n\n  ci-gate:\n"
                workflow = WORKFLOW.replace("\n  ci-gate:\n", job)
                self.assertEqual(sorted(workflow_jobs(workflow)), sorted([*self.jobs(), job_id]))

    def test_the_gate_needs_exactly_every_other_job_and_the_script_knows_them(self) -> None:
        jobs = self.jobs()
        gate = jobs.pop("ci-gate")
        needed = re.search(r"(?ms)^    needs:\n((?:      - \S+\n)+)", gate).group(1).split()[1::2]
        self.assertEqual(sorted(needed), sorted(jobs))
        self.assertEqual(sorted(needed), sorted({*ci_gate.ALWAYS, *ci_gate.PULL_REQUEST_ONLY, *ci_gate.FULL_TIER}))

    def test_exactly_the_packaging_jobs_depend_on_the_full_tier(self) -> None:
        # Nothing else may be conditional on the tier at job level, apart from the
        # jobs a documentation-only change skips.
        gated = {name for name, body in self.jobs().items()
                 if re.search(r"(?m)^    if:.*outputs\.tier", body)}
        self.assertEqual(gated, set(ci_gate.FULL_TIER) | set(ci_gate.DOCS_SKIPPABLE))
        for name in ci_gate.DOCS_SKIPPABLE:
            self.assertIn("outputs.tier != 'docs'", self.jobs()[name], name)

    def test_the_security_audit_is_required_on_every_tier_and_event(self) -> None:
        # Jobs may start without waiting for the audit; the gate never passes without it.
        self.assertIn("security", ci_gate.ALWAYS)
        for tier in ci_gate.TIERS:
            for event in ci_gate.EVENTS:
                for result in BAD + ("skipped",):
                    jobs = needs(tier, event)
                    jobs["security"]["result"] = result
                    self.assertIn(f"security: {result}", ci_gate.problems(jobs, event), (tier, event, result))

    def test_the_gate_always_runs_and_cannot_be_softened(self) -> None:
        gate = self.jobs()["ci-gate"]
        # A skipped required check counts as passed, so !cancelled() or success() would be wrong.
        self.assertIn("if: ${{ always() }}", gate)
        self.assertIn("name: CI gate", gate)
        self.assertIn("CI_GATE_NEEDS: ${{ toJSON(needs) }}", gate)
        self.assertIn("CI_GATE_EVENT: ${{ github.event_name }}", gate)
        self.assertNotIn("continue-on-error", gate)
        self.assertNotIn("uses: actions/cache", gate)

    def test_every_job_has_a_bounded_timeout(self) -> None:
        # A hung test (FIFO, sleep, deadlock) must not burn the 6 h runner default.
        release = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
        for name, text in (("ci.yml", WORKFLOW), ("release.yml", release)):
            for job_id, body in workflow_jobs(text).items():
                with self.subTest(workflow=name, job=job_id):
                    found = re.findall(r"(?m)^    timeout-minutes: (\d+)\s*$", body)
                    self.assertEqual(len(found), 1, "exactly one job-level timeout-minutes")
                    self.assertTrue(1 <= int(found[0]) <= 120, found[0])


if __name__ == "__main__":
    unittest.main()
