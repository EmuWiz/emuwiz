#!/usr/bin/env python3
"""Tests for the retirement-window coordination changes (2026-11-10):

* `emuwiz-cargo-retention window ...` and its cargo-iso effect (a courtesy lease only);
* the bounded authorization ticket of `emuwiz-cargo-retire` (retries of an UNCHANGED manifest);
* the release feeder `emuwiz-lean-check` tolerating the INCOMPLETE_PROCESS_VISIBILITY reason.

Synthetic worktrees, fake cargo, private HOME and temp targets only.  The per-path live process,
mapping and PID-reuse checks are not touched; their own suites (test_emuwiz_cargo_retire*.py)
must keep passing.
"""
import importlib.machinery
import importlib.util
import json
import os
import signal
import subprocess
import sys
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True
import test_emuwiz_cargo_retention as T  # noqa: E402
import test_emuwiz_cargo_retire as R  # noqa: E402

LEAN = os.path.join(HERE, "emuwiz-lean-check")


class Window(T.Env):
    def build_log(self):
        log = os.path.join(self.tmp, "fake.log")
        self.env["FAKE_LOG"] = log
        return log

    def builds(self, log):
        try:
            with open(log) as handle:
                return len(handle.read().splitlines())
        except OSError:
            return 0

    def open_window(self, wt, *extra):
        return self.ret("window", "open", wt, "--reason", "test", *extra)

    def test_open_window_stops_new_cargo_iso_builds_without_running_cargo(self):
        log = self.build_log()
        wt, other = self.worktree("wt-w"), self.worktree("wt-other")
        self.assertEqual(self.iso(wt, "check").returncode, 0)
        self.assertEqual(self.iso(other, "check").returncode, 0)
        self.assertEqual(self.builds(log), 2)
        r = self.open_window(wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        blocked = self.iso(wt, "check")
        self.assertEqual(blocked.returncode, 75)
        self.assertIn("nothing was built", blocked.stderr)
        self.assertEqual(self.builds(log), 2, "cargo must not run in a leased worktree")
        self.assertEqual(self.iso(other, "check").returncode, 0)  # other worktrees keep building
        self.assertEqual(self.builds(log), 3)
        self.assertEqual(self.ret("window", "close", wt).returncode, 0)
        self.assertEqual(self.iso(wt, "check").returncode, 0)

    def test_window_expires_by_itself_and_ttl_is_capped(self):
        log = self.build_log()
        wt = self.worktree("wt-ttl")
        self.assertEqual(self.iso(wt, "check").returncode, 0)
        too_long = self.open_window(wt, "--ttl-minutes", "241")
        self.assertNotEqual(too_long.returncode, 0)
        self.assertIn("cannot be made permanent", too_long.stderr)
        self.assertFalse(os.path.isdir(os.path.join(self.reg, "windows")) and os.listdir(os.path.join(self.reg, "windows")))
        self.assertEqual(self.open_window(wt, "--ttl-minutes", "5").returncode, 0)
        self.assertEqual(self.iso(wt, "check").returncode, 75)
        later = dict(self.env, EMUWIZ_RETENTION_NOW=str(time.time() + 3600))
        self.assertEqual(self.iso(wt, "check", env=later).returncode, 0)

    def test_a_broken_window_directory_never_blocks_a_build(self):
        wt = self.worktree("wt-broken")
        self.assertEqual(self.iso(wt, "check").returncode, 0)
        os.makedirs(os.path.join(self.reg, "windows"), exist_ok=True)
        with open(os.path.join(self.reg, "windows", "junk.json"), "w") as handle:
            handle.write("{not json")
        self.assertEqual(self.iso(wt, "check").returncode, 0)
        status = self.ret("window", "status", "--json")
        self.assertEqual(status.returncode, 0, status.stderr)
        self.assertEqual(json.loads(status.stdout)[0]["state"], "INVALID")

    def test_windows_are_owner_scoped(self):
        wt = self.worktree("wt-owner")
        self.assertEqual(self.iso(wt, "check").returncode, 0)
        self.assertEqual(self.open_window(wt).returncode, 0)
        other = dict(self.env, EMUWIZ_OWNER="someone-else")
        r = self.ret("window", "close", wt, env=other)
        self.assertIn("opened by", r.stderr)
        self.assertEqual(self.iso(wt, "check").returncode, 75, "another owner must not end the lease")
        self.assertEqual(self.ret("window", "close", "--all").returncode, 0)
        self.assertEqual(self.iso(wt, "check").returncode, 0)

    def test_status_reports_holders_by_pid_and_start_time_and_signals_nothing(self):
        wt = self.worktree("wt-holder")
        self.assertEqual(self.iso(wt, "check").returncode, 0)
        self.assertEqual(self.open_window(wt).returncode, 0)
        holder = subprocess.Popen(["sleep", "60"], cwd=wt)
        self.addCleanup(lambda: (holder.kill(), holder.wait()))
        status = json.loads(self.ret("window", "status", "--json").stdout)
        holders = status[0]["holders"]
        mine = [h for h in holders if h["pid"] == holder.pid]
        self.assertEqual(len(mine), 1, holders)
        self.assertIn("cwd", mine[0]["holds"])
        self.assertIsInstance(mine[0]["start_ticks"], int)  # identity is (pid, start time), not a bare PID
        self.assertIsNone(holder.poll(), "status is read-only: it must not signal anything")


class Ticket(R.Corrections):
    def authorize(self, path, digest, *extra):
        return subprocess.run([sys.executable, R.RETIRE, "--authorize", "--manifest", path,
                               "--approved-sha256", digest, *extra],
                              env=self.env, capture_output=True, text=True)

    def ticket_file(self, digest):
        return os.path.join(self.reg, "authorizations", digest + ".json")

    def spend(self, path, digest, **kw):
        return self.run_retire(path, digest, extra_args=["--use-authorization"], execute=True, **kw)

    def test_authorize_records_a_private_bounded_ticket_and_deletes_nothing(self):
        wt, t, path, digest = self.cache("wt-auth")
        r = self.authorize(path, digest, "--authorization-max-runs", "2")
        self.assertEqual(r.returncode, 0, r.stderr)
        ticket = T.jload(self.ticket_file(digest))
        self.assertEqual((ticket["digest"], ticket["max_runs"], ticket["runs"]), (digest, 2, []))
        self.assertEqual(os.stat(self.ticket_file(digest)).st_mode & 0o777, 0o600)
        self.assertTrue(self.exists(t, "debug/deps"))
        bad = self.authorize(path, "0" * 64)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("MANIFEST_DIGEST_MISMATCH", bad.stderr)
        for flag, value in (("--authorization-max-runs", "11"), ("--authorization-ttl-minutes", "481")):
            self.assertNotEqual(self.authorize(path, digest, flag, value).returncode, 0)

    def test_no_ticket_unsafe_ticket_expired_ticket_and_changed_manifest_all_refuse_before_deleting(self):
        wt, t, path, digest = self.cache("wt-refuse")
        rc, r = self.spend(path, digest)
        self.assertEqual(r["refused"]["code"], "AUTHORIZATION_MISSING")
        self.assertEqual(self.authorize(path, digest).returncode, 0)
        os.chmod(self.ticket_file(digest), 0o644)
        rc, r = self.spend(path, digest)
        self.assertEqual(r["refused"]["code"], "AUTHORIZATION_UNSAFE")
        os.chmod(self.ticket_file(digest), 0o600)
        ticket = T.jload(self.ticket_file(digest))
        ticket["expires"] = time.time() - 1
        T.jdump(ticket, self.ticket_file(digest))
        os.chmod(self.ticket_file(digest), 0o600)
        rc, r = self.spend(path, digest)
        self.assertEqual(r["refused"]["code"], "AUTHORIZATION_EXPIRED")
        # a different manifest has a different digest: the old ticket does not cover it
        path2, digest2 = self.manifest([self.group(wt, t, ["debug/deps"])], name="manifest2.json")
        self.assertNotEqual(digest, digest2)
        rc, r = self.spend(path2, digest2)
        self.assertEqual(r["refused"]["code"], "AUTHORIZATION_MISSING")
        self.assertTrue(self.exists(t, "debug/deps"))
        self.assertEqual(T.jload(self.ticket_file(digest))["runs"], [])

    def test_late_process_holds_the_run_then_the_same_ticket_finishes_the_unchanged_manifest(self):
        wt, t, path, digest = self.cache("wt-late-proc")
        self.assertEqual(self.authorize(path, digest, "--authorization-max-runs", "2").returncode, 0)
        late = subprocess.Popen(["sleep", "60"], cwd=wt)  # a process appears in the source worktree
        try:
            rc, r = self.spend(path, digest)
            self.assertNotEqual(r["groups"][0]["outcome"], "RETIRED", r)
            self.assertEqual(r["totals"]["accounted_freed_bytes"], 0)
            self.assertTrue(self.exists(t, "debug/deps"), "per-path process checks still refuse")
            self.assertEqual(r["authorization"]["run"], 1)
        finally:
            late.kill()
            late.wait()
        rc, r = self.spend(path, digest)
        self.assertEqual(r["authorization"]["run"], 2)
        self.assertEqual(r["groups"][0]["outcome"], "RETIRED", r)
        self.assertFalse(self.exists(t, "debug/deps"))

    def test_partial_run_is_recovered_by_the_same_ticket_and_the_run_budget_is_enforced(self):
        wt, t, path, digest = self.cache("wt-partial", ["debug/deps"])
        self.assertEqual(self.authorize(path, digest, "--authorization-max-runs", "1").returncode, 0)
        fired = []

        def hook(stage):
            if stage.startswith("before-unlink") and not fired:
                fired.append(1)
                with open(os.path.join(t, "debug", "deps", "late.txt"), "w") as handle:
                    handle.write("late")  # a writer arrives mid-entry
        self.set_hook(hook)
        rc, r = self.spend(path, digest)
        self.assertEqual(r["groups"][0]["paths"][0]["outcome"], "PARTIAL", r)
        self.assertTrue(self.exists(t, "debug/deps/late.txt"))
        self.set_hook(None)
        rc, r = self.spend(path, digest)  # budget (1 run) is spent: explicit owner action needed
        self.assertEqual(r["refused"]["code"], "AUTHORIZATION_EXHAUSTED")
        self.assertTrue(self.exists(t, "debug/deps/late.txt"))

    def test_a_killed_run_still_spends_its_run_and_a_refused_run_does_not(self):
        wt, t, path, digest = self.cache("wt-killed")
        self.assertEqual(self.authorize(path, digest, "--authorization-max-runs", "3").returncode, 0)
        body = (
            "state = {'entries': 0}\n"
            "def hook(stage):\n"
            "    if stage.startswith('before-entry'):\n"
            "        state['entries'] += 1\n"
            "    if stage.startswith('before-rmdir') and state['entries'] == 2:\n"
            "        os.kill(os.getpid(), signal.SIGKILL)\n"
            "mod._hook = hook\n"
        )
        script = self.driver(body)
        r = subprocess.run([sys.executable, "-I", script, R.RETIRE, "--manifest", path, "--approved-sha256", digest,
                            "--receipt-dir", self.receipts, "--json", "--execute", "--use-authorization"],
                           env=self.env, capture_output=True, text=True)
        self.assertEqual(r.returncode, -9, r.stderr)
        self.assertEqual(len(T.jload(self.ticket_file(digest))["runs"]), 1, "spent before deletion began")
        # the incomplete journal blocks the next run (existing safety); that refusal costs no run
        rc, r2 = self.spend(path, digest)
        self.assertEqual(r2["refused"]["code"], "INCOMPLETE_JOURNAL_PRESENT")
        self.assertEqual(len(T.jload(self.ticket_file(digest))["runs"]), 1)


# Ticket reuses the Corrections fixtures only; do not re-run the inherited retirement tests here.
for _name in dir(R.Corrections):
    if _name.startswith("test_"):
        setattr(Ticket, _name, None)


class Feeder(unittest.TestCase):
    """emuwiz-lean-check candidates(): INCOMPLETE_PROCESS_VISIBILITY alone must not hide a release
    candidate; any other reason still does."""

    def setUp(self):
        import tempfile
        import shutil
        self.tmp = tempfile.mkdtemp(prefix="emuwiz-feeder-test.")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        loader = importlib.machinery.SourceFileLoader("lean_under_test", LEAN)
        spec = importlib.util.spec_from_loader(loader.name, loader)
        self.lean = importlib.util.module_from_spec(spec)
        loader.exec_module(self.lean)
        self.repo = os.path.join(self.tmp, "repo")
        git = lambda *a: subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *a],
                                        check=True, capture_output=True)
        git("init", "-q", self.repo)
        git("-C", self.repo, "commit", "-q", "--allow-empty", "-m", "init")
        git("-C", self.repo, "update-ref", "refs/remotes/origin/main", "HEAD")
        self.root = os.path.join(self.tmp, "targets")
        self.target = os.path.join(self.root, "t1")
        os.makedirs(os.path.join(self.target, "debug"))
        old = time.time() - 5 * 86400
        for p in (self.target, os.path.join(self.target, "debug")):
            os.utime(p, (old, old))

    def status(self, state="IDLE", reasons=("NOT_RELEASED",)):
        return {"targets": [{"name": "t1", "state": state, "reasons": list(reasons),
                             "worktree": self.repo, "allocated": 1}]}

    def names(self, status):
        return [c[3] for c in self.lean.candidates(status, self.root, 24, self.repo)]

    def test_unprivileged_status_with_visibility_reason_is_still_released(self):
        self.assertEqual(self.names(self.status()), ["t1"])
        self.assertEqual(self.names(self.status(reasons=("INCOMPLETE_PROCESS_VISIBILITY", "NOT_RELEASED"))), ["t1"])

    def test_every_other_reason_and_state_still_excludes(self):
        for reasons in (("INCOMPLETE_PROCESS_VISIBILITY", "NOT_RELEASED", "PINNED"),
                        ("INCOMPLETE_PROCESS_VISIBILITY", "NOT_RELEASED", "NONPARTICIPATING"),
                        ("INCOMPLETE_PROCESS_VISIBILITY", "NOT_RELEASED", "DIRECTORY_IDENTITY_CHANGED"),
                        ("INCOMPLETE_PROCESS_VISIBILITY",)):
            self.assertEqual(self.names(self.status(reasons=reasons)), [], reasons)
        for state in ("RELEASED", "ACTIVE", "PROTECTED", "UNTRACKED"):
            self.assertEqual(self.names(self.status(state=state, reasons=("INCOMPLETE_PROCESS_VISIBILITY", "NOT_RELEASED"))),
                             [], state)

    def test_dirty_worktree_and_unmerged_head_still_exclude(self):
        with open(os.path.join(self.repo, "dirty.txt"), "w") as handle:
            handle.write("x")
        self.assertEqual(self.names(self.status(reasons=("INCOMPLETE_PROCESS_VISIBILITY", "NOT_RELEASED"))), [])


if __name__ == "__main__":
    unittest.main()
