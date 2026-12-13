#!/usr/bin/env python3
"""Tests for gitlab_route.py. GitHub, GitLab and git are stand-ins; nothing leaves the machine."""
import contextlib
import hashlib
import io
import json
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import gitlab_route as g  # noqa: E402

HEAD, HEAD2, MERGE, TREE = "a" * 40, "b" * 40, "c" * 40, "d" * 40
NATIVE = {"id": 1, "category": "/language:rust", "analysis_key": ".github/workflows/codeql.yml:analyze-rust", "error": "",
          "tool": {"name": "CodeQL", "version": "2.27.6"}, "rules_count": 2}


def sarif(findings=("x",), **over):
    metrics = [{"ruleId": "rust/summary/summary-statistics", "message": {"text": t}, "value": v}
               for t, v in (("Files extracted - total user", over.get("files", 100)), ("Extraction errors", over.get("errors", 0)))]
    return {"version": "2.1.0", "runs": [{
        "tool": {"driver": {"name": "CodeQL", "semanticVersion": "2.27.6", "rules": [{}, {}][: over.get("rules", 2)]}},
        "invocations": [{"executionSuccessful": over.get("ok", True)}], "properties": {"metricResults": metrics},
        "results": [{"ruleId": f, "partialFingerprints": {"primaryLocationLineHash": f},
                     "locations": [{"physicalLocation": {"artifactLocation": {"uri": "a.rs"}}}]} for f in findings]}]}


def analysis(sha=MERGE, manifest=None, **over):
    raw = json.dumps(sarif(**over)).encode()
    man = {"sha": sha, "cli": "2.27.6", "suite": "rust-code-scanning", "mode": "none",
           "sarif_sha256": hashlib.sha256(raw).hexdigest()}
    man.update(manifest or {})
    return man, raw


class VerifyAnalysis(unittest.TestCase):
    def check(self, man, raw):
        g.verify_analysis(MERGE, "2.27.6", 2, 90, man, raw)

    def test_good(self):
        self.check(*analysis())

    def test_every_doubt_is_refused(self):
        for man, raw in (analysis(sha=HEAD), analysis(manifest={"cli": "2.0.0"}), analysis(manifest={"suite": "x"}),
                         analysis(manifest={"sarif_sha256": "0" * 64}), analysis(files=50), analysis(errors=1),
                         analysis(ok=False), analysis(rules=1)):
            with self.assertRaises(g.Fail):
                self.check(man, raw)


def results(summary="passed=10 failed=0", failures="", code="0", abnormal=""):
    files = {"COMMIT.txt": HEAD + "\n", "summary.txt": summary + "\n", "failures.txt": failures,
             "cargo-exit.txt": code + "\n", "abnormal.txt": abnormal}
    files = {k: v.encode() for k, v in files.items()}
    files["SHA256SUMS"] = "".join(f"{hashlib.sha256(v).hexdigest()}  {k}\n" for k, v in files.items()).encode()
    return files


class Tests(unittest.TestCase):
    KNOWN = "test env::needs_landlock ... FAILED"

    def judge(self, job="success", **kw):
        return g.judge_tests(results(**kw), job, self.KNOWN + "\n")[0]

    def test_verdicts(self):
        known = {"summary": "passed=9 failed=1", "failures": self.KNOWN + "\n", "code": "101"}
        self.assertEqual(self.judge(), "success")
        self.assertEqual(self.judge("failed", **known), "success")
        self.assertEqual(self.judge("failed", summary="passed=9 failed=1", failures="test a::broke ... FAILED\n", code="101"), "failure")
        self.assertEqual(self.judge("failed", **dict(known, abnormal="  process didn't exit successfully\n")), "failure")
        self.assertEqual(self.judge("failed", code="101"), "failure")
        self.assertEqual(self.judge("failed", **dict(known, summary="passed=9 failed=2")), "failure")
        self.assertEqual(self.judge(summary="passed=0 failed=0"), "failure")
        self.assertEqual(self.judge("failed"), "failure")

    def test_checksums_and_commit(self):
        g.verify_results(HEAD, results())
        for sha, change in ((HEAD2, {}), (HEAD, {"failures.txt": b"changed"})):
            with self.assertRaises(g.Fail):
                g.verify_results(sha, dict(results(), **change))


class Await(unittest.TestCase):
    """The GitHub side: True only with every condition met."""

    def setUp(self):
        self.statuses = [{"context": g.UPLOAD_CONTEXT, "state": "success", "creator": {"login": g.OWNER}}]
        self.labels = [{"name": "gitlab-codeql"}]
        self.findings = ("x",)
        self.upload = dict(NATIVE, id=2, analysis_key="", commit_sha=MERGE, results_count=1)
        self.parents = ["e" * 40, HEAD]
        self.old = g.gh_json, g.gh_sarif
        g.gh_json, g.gh_sarif = self.gh, lambda i: sarif(("x",) if i == 1 else self.findings)
        self.tmp = tempfile.TemporaryDirectory()
        self.out = pathlib.Path(self.tmp.name) / "o.sarif"

    def tearDown(self):
        g.gh_json, g.gh_sarif = self.old
        self.tmp.cleanup()

    def gh(self, path, *a, **k):
        if "/pulls/" in path:
            return {"labels": self.labels}
        if "/statuses" in path:
            return self.statuses
        if "ref=refs/heads/main" in path:
            return [NATIVE]
        if "ref=refs/pull/" in path:
            return [self.upload]
        return {"tree": {"sha": TREE}, "parents": [{"sha": p} for p in self.parents]}

    def go(self, attempt=1):
        with contextlib.redirect_stdout(io.StringIO()):
            return g.await_analysis(7, HEAD, MERGE, self.out, attempt)

    def test_accepts_a_matching_upload(self):
        self.assertEqual(self.go(), "used")
        self.assertTrue(self.out.exists())

    def test_an_unfinished_result_defers_once_and_a_rerun_never_waits(self):
        for statuses in ([], [dict(self.statuses[0], state="pending")]):
            self.statuses = statuses
            self.assertEqual((self.go(1), self.go(2)), ("defer", "scan"))
            self.assertFalse(self.out.exists())

    def test_refusals(self):
        def failed():
            self.statuses[0].update(state="failure", description="d")

        def forged():
            self.statuses[0]["creator"] = {"login": "github-actions[bot]"}

        def unlabelled():
            self.labels = []

        def new_finding():
            self.findings = ("x", "y")

        def other_head():
            self.parents = ["e" * 40, HEAD2]

        def native_only():
            self.upload = dict(NATIVE, commit_sha=MERGE)

        def old_version():
            self.upload["tool"] = {"name": "CodeQL", "version": "2.0.0"}

        def fewer_rules():
            self.upload["rules_count"] = 1

        for case in (failed, forged, unlabelled, new_finding, other_head, native_only, old_version, fewer_rules):
            with self.subTest(case.__name__):
                self.tmp.cleanup()
                g.gh_json, g.gh_sarif = self.old
                self.setUp()
                case()
                self.assertEqual(self.go(2 if case is forged else 1), "scan")   # a forged status is ignored
                self.assertFalse(self.out.exists())


class Fake(g.Coordinator):
    """A coordinator whose GitHub, GitLab and git are dictionaries."""

    def __init__(self, tmp):
        base = pathlib.Path(tmp)
        (base / "baseline").write_text("")
        super().__init__({"HOME": tmp, "GITLAB_ROUTE_STATE": tmp + "/state", "GITLAB_ROUTE_BASELINE": tmp + "/baseline"})
        self.prs = [self.pr(7, HEAD, "gitlab-lint")]
        self.pipelines, self.posted, self.cancelled, self.used, self.down = {}, [], [], 100, False
        self.job_commit, self.reason = None, "script_failure"

    def pr(self, n, head, *labels, fork=False, draft=False):
        return {"number": n, "headRefOid": head, "isDraft": draft, "isCrossRepository": fork, "labels": [{"name": x} for x in labels]}

    def wanted(self):
        old = g.run
        g.run = lambda *a, **k: json.dumps(self.prs).encode()
        try:
            return super().wanted()
        finally:
            g.run = old

    def git(self, *a, **k):
        return ""

    def used_minutes(self):
        return self.used

    def post(self, sha, context, state, description, url=""):
        self.posted.append((sha, context, state))

    def config_since(self):
        return "2026-01-01T00:00:00Z"

    def gl(self, method, path, body=None, raw=False):
        if self.down:
            raise g.Fail("GitLab GET -> HTTP 503")
        if path.endswith("/cancel"):
            self.cancelled.append(int(path.split("/")[-2]))
            return {}
        if method == "POST":
            pid = len(self.pipelines) + 1
            head = self.prs[0]["headRefOid"]
            self.pipelines[pid] = {"id": pid, "sha": head, "status": "running", "ref": body["ref"], "web_url": "u",
                                   "created_at": "2026-12-13T00:00:00Z"}
            return self.pipelines[pid]
        if "?sha=" in path:
            sha = path.split("sha=")[1].split("&")[0]
            return [p for p in self.pipelines.values() if p["sha"] == sha]
        if "/jobs" in path:
            p = self.pipelines[int(path.split("/")[3])]
            return [{"id": p["id"], "name": "dev-lint", "status": p["status"], "failure_reason": self.reason,
                     "commit": {"id": self.job_commit or p["sha"]}}]
        return self.pipelines[int(path.split("/")[3])]


class Tick(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.c = Fake(self.tmp.name)
        self.quiet = contextlib.redirect_stdout(io.StringIO())
        self.quiet.__enter__()

    def tearDown(self):
        self.quiet.__exit__(None, None, None)
        self.tmp.cleanup()

    def states(self):
        return [p[2] for p in self.c.posted]

    def test_starts_once_then_reports_success_once(self):
        for _ in range(3):
            self.c.tick()
        self.assertEqual((len(self.c.pipelines), self.states()), (1, ["pending"]))
        self.c.pipelines[1]["status"] = "success"
        self.c.tick()
        self.c.tick()
        self.assertEqual((len(self.c.pipelines), self.states()), (1, ["pending", "success"]))

    def test_failure_stays_failed(self):
        self.c.tick()
        self.c.pipelines[1]["status"] = "failed"
        for _ in range(3):
            self.c.tick()
        self.assertEqual((len(self.c.pipelines), self.states()), (1, ["pending", "failure"]))

    def test_infrastructure_failure_wrong_commit_cancel_and_timeout_are_errors(self):
        def age():
            self.c.pipelines[1]["status"] = "running"
            f = self.c.dir / "state.json"
            state = json.loads(f.read_text())
            state["7:lint"]["started"] = 0
            f.write_text(json.dumps(state))

        for setup in (lambda: setattr(self.c, "reason", "runner_system_failure"), lambda: setattr(self.c, "job_commit", HEAD2),
                      lambda: self.c.pipelines[1].update(status="canceled"), age):
            with self.subTest():
                self.tearDown()
                self.setUp()
                self.c.tick()
                self.c.pipelines[1]["status"] = "failed"
                setup()
                self.c.tick()
                self.assertEqual(self.states(), ["pending", "error"])

    def test_new_head_cancels_the_old_run_first(self):
        self.c.tick()
        self.c.prs = [self.c.pr(7, HEAD2, "gitlab-lint")]
        self.c.tick()
        self.assertEqual(self.c.cancelled, [1])
        self.assertEqual(self.c.posted[1][::2], (HEAD, "error"))
        self.assertEqual(self.c.posted[2][::2], (HEAD2, "pending"))

    def test_closed_pull_request_is_cancelled(self):
        self.c.tick()
        self.c.prs = []
        self.c.tick()
        self.assertEqual((self.c.cancelled, self.states()), ([1], ["pending", "error"]))

    def test_forks_unlabelled_and_draft_codeql_are_never_dispatched(self):
        self.c.prs = [self.c.pr(7, HEAD, "gitlab-lint", fork=True), self.c.pr(8, HEAD),
                      self.c.pr(9, HEAD, "gitlab-codeql", draft=True)]
        self.c.tick()
        self.assertEqual((self.c.pipelines, self.c.posted), ({}, []))

    def test_reuses_an_identical_pipeline(self):
        self.c.pipelines[1] = {"id": 1, "sha": HEAD, "status": "success", "ref": "ci-dev/pr-7--lint", "web_url": "u",
                               "created_at": "2026-12-13T00:00:00Z"}
        self.c.tick()
        self.c.tick()
        self.assertEqual((len(self.c.pipelines), self.states()), (1, ["pending", "success"]))

    def test_upload_off_keeps_the_result_and_sends_nothing(self):
        def refuse(*a, **k):
            raise AssertionError("nothing may be sent to GitHub with upload off")

        self.c.upload = False
        self.c.artifact = lambda job, path: b'{"runs": [{"results": []}]}' if path.endswith("sarif") else b"{}"
        names = ("main_native_analysis", "verify_analysis", "gh_sarif", "gh_json")
        old = {n: getattr(g, n) for n in names}
        g.main_native_analysis = lambda: {"id": 1, "tool": {"version": "1"}, "rules_count": 1}
        g.verify_analysis = lambda *a: None
        g.gh_sarif = lambda i: {"runs": [{"results": []}]}
        g.gh_json = refuse
        try:
            entry = {"pr": 7, "mode": "codeql", "head": HEAD, "sha": HEAD, "pipeline": 1}
            self.c.collect_codeql(entry, {"status": "success"}, "success")
        finally:
            for n in names:
                setattr(g, n, old[n])
        self.assertEqual((entry["result"], self.states()), ("success", ["success"]))
        self.assertIn("not uploaded", entry["description"])

    def test_a_deferred_job_is_rerun_once_its_run_has_ended(self):
        calls, run_state = [], {"status": "in_progress"}

        def gh(path, *a, **k):
            if "/pulls/" in path:
                return {"head": {"sha": HEAD}}
            if "/workflows/" in path:
                return {"workflow_runs": [dict(run_state, id=5)]}
            return {"jobs": [{"id": 9, "name": "Analyze (rust)", "conclusion": "failure", "run_attempt": 1}]}

        old = g.gh_json, g.run
        g.gh_json, g.run = gh, lambda argv, **k: calls.append(argv) or b""
        try:
            entry = {"pr": 7, "head": HEAD}
            self.assertFalse(self.c.rerun_deferred(entry))
            self.assertEqual(calls, [])
            run_state["status"] = "completed"
            self.assertTrue(self.c.rerun_deferred(entry))
            self.assertTrue(calls[0][2].endswith("/actions/jobs/9/rerun"))
            self.assertTrue(self.c.rerun_deferred({"pr": 7, "head": HEAD2}))
            self.assertEqual(len(calls), 1)
        finally:
            g.gh_json, g.run = old

    def test_allowance_refuses_and_says_so(self):
        for used in (48499, None):
            with self.subTest(used=used):
                self.tearDown()
                self.setUp()
                self.c.used = used
                self.c.tick()
                self.assertEqual((self.c.pipelines, self.states()), ({}, ["error"]))

    def test_removing_and_adding_the_label_retries_a_failure_only_then(self):
        self.c.tick()
        self.c.pipelines[1]["status"] = "failed"
        self.c.tick()
        labelled, self.c.prs = self.c.prs, []
        self.c.tick()
        self.c.tick()
        self.c.prs = labelled
        self.c.tick()
        self.assertEqual((len(self.c.pipelines), self.states()), (2, ["pending", "failure", "pending"]))

    def test_missing_test_results_retry_unless_really_absent(self):
        entry = {"pr": 7, "mode": "test", "head": HEAD, "sha": HEAD, "pipeline": 1}
        for error, status, expected in (("HTTP 503", "failed", []), ("HTTP 503", "success", []),
                                        ("HTTP 404", "failed", ["failure"])):
            with self.subTest(error=error, status=status):
                self.c.posted.clear()

                def artifact(job, path, error=error):
                    raise g.Fail(error)

                self.c.artifact = artifact
                try:
                    self.c.collect_test(dict(entry), {"id": 1, "status": status}, status)
                except g.Fail:
                    pass
                self.assertEqual(self.states(), expected)

    def test_unavailable_gitlab_is_reported_as_error(self):
        self.c.down = True
        for _ in range(g.MAX_ATTEMPTS + 2):
            self.c.tick()
        self.assertEqual(self.states(), ["error"])


if __name__ == "__main__":
    unittest.main()
