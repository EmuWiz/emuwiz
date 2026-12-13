#!/usr/bin/env python3
import collections
import contextlib
import io
import json
import pathlib
import tempfile
import unittest

import codeql_release_gate as g

SHA = "a" * 40


def rule(rid, level="warning", severity=None, problem="warning"):
    properties = {"problem.severity": problem}
    if severity:
        properties["security-severity"] = severity
    return {"id": rid, "defaultConfiguration": {"level": level}, "properties": properties}


def sarif(*results):
    rules = [rule("low", severity="5.0"), rule("high", severity="7.0"), rule("err", level="error", problem="error")]
    return {"runs": [{"tool": {"driver": {}, "extensions": [{"rules": rules}]}, "results": [
        {"ruleId": r, "locations": [{"physicalLocation": {"artifactLocation": {"uri": "f"}}}],
         "partialFingerprints": {"primaryLocationLineHash": h}} for r, h in results]}]}


class Gate(unittest.TestCase):
    def setUp(self):
        self.old = g.api, g.BASELINE
        self.tmp = tempfile.TemporaryDirectory()
        g.BASELINE = pathlib.Path(self.tmp.name) / "b.json"
        self.results = [("high", "1"), ("low", "2")]
        self.languages = list(g.LANGUAGES)
        g.api = self.api

    def tearDown(self):
        g.api, g.BASELINE = self.old
        self.tmp.cleanup()

    def api(self, path, accept=""):
        if "analyses?" in path:
            return [{"commit_sha": SHA, "category": f"/language:{language}", "analysis_key": g.WORKFLOW + "x",
                     "id": i} for i, language in enumerate(self.languages)]
        return sarif(*self.results) if path.endswith("/4") else sarif()

    def go(self, mode="check"):
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return g.main([mode, SHA])

    def test_only_new_serious_results_fail(self):
        self.go("baseline")
        self.assertEqual(json.loads(g.BASELINE.read_text())["results"], [["rust", "high", "f", "1", 1]])
        self.assertEqual(self.go(), 0)
        for extra, want in ((("low", "3"), 0), (("high", "3"), 1), (("err", "3"), 1), (("high", "1"), 1),
                            (("unknown", "3"), 1)):
            self.results = [("high", "1"), ("low", "2"), extra]
            self.assertEqual(self.go(), want, extra)

    def test_a_missing_language_refuses(self):
        self.go("baseline")
        self.languages.remove("rust")
        with self.assertRaises(SystemExit):
            self.go()


if __name__ == "__main__":
    unittest.main()
