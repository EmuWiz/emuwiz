#!/usr/bin/env python3
"""GitHub <-> GitLab route for EmuWiz: GitHub controls, GitLab only adds compute.

  gitlab_route.py tick            on the coordinating machine (timer): start, watch and report GitLab jobs
  gitlab_route.py await           in GitHub's `Analyze (rust)` job: take a verified GitLab analysis, scan here, or defer

A pull request asks for GitLab jobs with labels (gitlab-codeql, gitlab-test, gitlab-build, gitlab-lint); only branches
of this repository are dispatched, never forks. Every result is bound to one exact commit. Anything missing, failed,
late or inconsistent is reported as failure or error, never success; `await` answers "scan here" on any doubt.
No GitHub runner waits for GitLab: while the result is not there, the job's first attempt fails at once ("defer") and
the coordinator reruns it when GitLab has answered. A later attempt never defers.
GitHub holds no GitLab credential. The GitLab token stays in its file and is only used through the `gl` helper.
See docs/GITLAB_CI.md.
"""
from __future__ import annotations

import base64
import datetime
import fcntl
import gzip
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import time

# The organisation repository: GitHub redirects reads of the old name, but refuses POSTs with HTTP 307.
REPO = "EmuWiz/emuwiz"
OWNER = "kiehntre"  # the login that runs the coordinator and posts its statuses
PROJECT = "89748103"
GITLAB_GIT = "https://gitlab.com/emuwiz/emuwiz.git"
UPLOAD_CONTEXT = "gitlab/codeql-upload"
CATEGORY = "/language:rust"
NATIVE_WORKFLOW = ".github/workflows/codeql.yml"
MODES = ("codeql", "test", "build", "lint")
# Compute minutes (GitLab charges this project 0.5 per runner minute) from runs measured 2026-12-10..13, rounded up.
ESTIMATE = {"codeql": 25, "test": 14, "build": 10, "lint": 6}
TIME_LIMIT = {"codeql": 100 * 60, "test": 100 * 60, "build": 90 * 60, "lint": 90 * 60}  # queueing included
RUNNING = ("created", "waiting_for_resource", "preparing", "pending", "running", "scheduled")
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
MAX_ATTEMPTS = 5


class Fail(Exception):
    """A verification or service failure. Never turned into a success."""


def run(argv, *, stdin=None, env=None, timeout=300) -> bytes:
    try:
        r = subprocess.run(argv, input=stdin, capture_output=True, env=env, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise Fail(f"{os.path.basename(argv[0])}: {type(e).__name__}")
    if r.returncode != 0:
        # the command line and stderr may name files; keep the last line only, never the environment
        last = r.stderr.decode("utf-8", "replace").strip().splitlines()[-1:] or [""]
        raise Fail(f"{os.path.basename(argv[0])} {argv[1] if len(argv) > 1 else ''} failed: {last[0][:160]}")
    return r.stdout


def gh_json(path: str, *args: str, stdin: bytes | None = None):
    out = run(["gh", "api", path, *args] + (["--input", "-"] if stdin is not None else []), stdin=stdin)
    try:
        return json.loads(out)
    except ValueError:
        raise Fail(f"GitHub {path.split('?')[0]}: not JSON")


def gh_sarif(analysis_id: int) -> dict:
    out = run(["gh", "api", "-H", "Accept: application/sarif+json", f"repos/{REPO}/code-scanning/analyses/{int(analysis_id)}"])
    try:
        return json.loads(out)
    except ValueError:
        raise Fail("GitHub SARIF is not JSON")


def result_keys(sarif: dict) -> set:
    """(rule, file, line fingerprint) of every result. A result without a fingerprint keys on its line number."""
    out = set()
    try:
        for r in [r for one in sarif["runs"] for r in one["results"]]:
            loc = (r.get("locations") or [{}])[0].get("physicalLocation", {})
            fp = (r.get("partialFingerprints") or {}).get("primaryLocationLineHash") or f"line{loc.get('region', {}).get('startLine')}"
            out.add((r.get("ruleId"), loc.get("artifactLocation", {}).get("uri"), fp))
    except (KeyError, TypeError, AttributeError):
        raise Fail("SARIF has no readable results")
    return out


def main_native_analysis() -> dict:
    """GitHub's own latest complete Rust analysis of main: the reference for version, rule count and known results."""
    found = gh_json(f"repos/{REPO}/code-scanning/analyses?ref=refs/heads/main&per_page=50")
    for a in found:
        if a.get("category") == CATEGORY and str(a.get("analysis_key", "")).startswith(NATIVE_WORKFLOW) and not a.get("error"):
            return a
    raise Fail("main has no native Rust analysis to compare with")


def commit_info(sha: str) -> tuple[str, list[str]]:
    c = gh_json(f"repos/{REPO}/git/commits/{sha}")
    return c["tree"]["sha"], [p["sha"] for p in c["parents"]]


def labels_of(pr: int) -> set:
    return {l["name"] for l in gh_json(f"repos/{REPO}/pulls/{int(pr)}")["labels"]}


# ------------------------------------------------------------------------------------------------ GitHub side

def pick_upload(analyses: list, head: str, tree: str, native: dict, info=commit_info) -> dict | None:
    """The uploaded analysis of a commit with exactly this tree, merged from exactly this head, or None."""
    for a in analyses:
        if a.get("category") != CATEGORY or str(a.get("analysis_key", "")).startswith(NATIVE_WORKFLOW):
            continue
        if a.get("error") or (a.get("tool") or {}).get("name") != "CodeQL":
            continue
        if a["tool"].get("version") != native["tool"]["version"] or a.get("rules_count") != native.get("rules_count"):
            continue
        t, parents = info(a["commit_sha"])
        if t == tree and len(parents) == 2 and parents[1] == head:
            return a
    return None


def await_analysis(pr: int, head: str, checkout_sha: str, out: pathlib.Path, attempt: int = 1) -> str:
    """"used": `out` holds a verified GitLab analysis of this checkout with no result main does not already have.
    "defer": GitLab has not answered yet; end this job now and let the coordinator rerun it. "scan": scan here.
    Never waits."""
    def say(text):
        print(f"gitlab route: {text}", flush=True)

    if not (SHA_RE.match(head) and SHA_RE.match(checkout_sha)):
        say("bad commit id; scanning here")
        return "scan"
    if "gitlab-codeql" not in labels_of(pr):
        say("pull request has no gitlab-codeql label; scanning here")
        return "scan"
    statuses = [s for s in gh_json(f"repos/{REPO}/commits/{head}/statuses?per_page=100")
                if s.get("context") == UPLOAD_CONTEXT and (s.get("creator") or {}).get("login") == OWNER]
    state = statuses[0]["state"] if statuses else None
    if state in (None, "pending"):
        if attempt > 1:
            say("no GitLab result on a rerun; scanning here")
            return "scan"
        say("GitLab has not answered yet; ending this job so it holds no runner")
        return "defer"
    if state != "success":
        say(f"GitLab reported {state}: {statuses[0].get('description')}; scanning here")
        return "scan"
    native = main_native_analysis()
    tree, _ = commit_info(checkout_sha)
    analyses = gh_json(f"repos/{REPO}/code-scanning/analyses?ref=refs/pull/{int(pr)}/merge&per_page=50")
    found = pick_upload(analyses, head, tree, native)
    if not found:
        say("no uploaded analysis matches this tree, head, CodeQL version and rule count; scanning here")
        return "scan"
    sarif = gh_sarif(found["id"])
    new = result_keys(sarif) - result_keys(gh_sarif(native["id"]))
    if new:
        say(f"the GitLab analysis has {len(new)} result(s) main does not have; scanning here")
        return "scan"
    for one in sarif["runs"]:  # these describe the upload, not this job
        one.pop("versionControlProvenance", None)
        one.pop("conversion", None)
    out.write_text(json.dumps(sarif))
    say(f"accepted analysis {found['id']} of {found['commit_sha']} ({found['results_count']} results, "
        f"{found['rules_count']} rules, CodeQL {found['tool']['version']}); same tree as {checkout_sha}")
    return "used"


# ------------------------------------------------------------------------------------------------ coordinator side

class Coordinator:
    def __init__(self, env=os.environ):
        home = pathlib.Path(env.get("HOME", "~")).expanduser()
        ledger = home / "emuwiz-audit-ledger"
        self.gl_bin = env.get("GITLAB_ROUTE_GL", str(ledger / "2026-12-02-mercury/gl"))
        self.usage_bin = env.get("GITLAB_ROUTE_USAGE", str(ledger / "2026-12-02-mercury/gitlab-ci"))
        self.askpass = env.get("GITLAB_ROUTE_ASKPASS", str(home / ".config/emuwiz-gitlab-askpass"))
        self.git_repo = env.get("GITLAB_ROUTE_REPO", str(home / "archivefs"))
        self.gitlab_git = env.get("GITLAB_ROUTE_GIT_URL", GITLAB_GIT)
        self.baseline = pathlib.Path(env.get("GITLAB_ROUTE_BASELINE",
                                             str(ledger / "2026-12-10-gitlab-dev/baseline-failures-main-4461ca98.txt")))
        self.dir = pathlib.Path(env.get("GITLAB_ROUTE_STATE", str(home / ".local/state/emuwiz-gitlab-route")))
        self.cap = int(env.get("GITLAB_ROUTE_CAP", "48500"))
        # "off": verify and keep the CodeQL result but send nothing to code scanning (while main does not adopt it)
        self.upload = env.get("GITLAB_ROUTE_UPLOAD", "on") != "off"
        self.dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        self.state: dict = {}

    # -- plumbing
    def log(self, text):
        print(f"{datetime.datetime.now(datetime.timezone.utc):%Y-%m-%dT%H:%M:%SZ} {text}", flush=True)

    def load(self):
        f = self.dir / "state.json"
        self.state = json.loads(f.read_text()) if f.exists() else {}   # unreadable state stops the tick: no duplicates

    def save(self):
        tmp = self.dir / "state.json.new"
        tmp.write_text(json.dumps(self.state, indent=1))
        tmp.replace(self.dir / "state.json")

    def gl(self, method, path, body=None, raw=False):
        args = [self.gl_bin, method, path, "-w", "\n%{http_code}"]
        if body is not None:
            args += ["-H", "Content-Type: application/json", "--data", json.dumps(body)]
        out, _, code = run(args).rpartition(b"\n")
        if not code.startswith(b"2"):
            raise Fail(f"GitLab {method} {path.split('?')[0]} -> HTTP {code.decode(errors='replace')}")
        if raw:
            return out
        try:
            return json.loads(out)
        except ValueError:
            raise Fail(f"GitLab {method} {path.split('?')[0]}: not JSON")

    def git(self, *args, timeout=600) -> str:
        env = dict(os.environ, GIT_ASKPASS=self.askpass, GIT_TERMINAL_PROMPT="0")
        return run(["git", "-C", self.git_repo, *args], env=env, timeout=timeout).decode("utf-8", "replace")

    def post(self, sha, context, state, description, url=""):
        required = [c["context"] for r in gh_json(f"repos/{REPO}/rules/branches/main") if r.get("type") == "required_status_checks"
                    for c in r["parameters"]["required_status_checks"]]
        if context in required:
            raise Fail(f"context {context} collides with a required check; refusing to post")
        body = {"state": state, "context": context, "description": description[:139]}
        if url:
            body["target_url"] = url
        gh_json(f"repos/{REPO}/statuses/{sha}", "-X", "POST", stdin=json.dumps(body).encode())
        self.log(f"status {context}={state} on {sha[:8]}: {description}")

    def used_minutes(self) -> int | None:
        try:
            m = re.match(r"about (\d+) of ", run([self.usage_bin, "usage"], timeout=600).decode())
        except Fail:
            return None
        return int(m.group(1)) if m else None

    # -- what should be running
    def wanted(self) -> dict:
        prs = json.loads(run(["gh", "pr", "list", "-R", REPO, "--state", "open", "--limit", "100",
                              "--json", "number,headRefOid,isDraft,isCrossRepository,labels"]))
        out = {}
        for pr in prs:
            if pr["isCrossRepository"] is not False:   # fork code is never sent to GitLab
                continue
            names = {l["name"] for l in pr["labels"]}
            for mode in MODES:
                if f"gitlab-{mode}" in names and not (mode == "codeql" and pr["isDraft"]):
                    out[f"{pr['number']}:{mode}"] = {"pr": pr["number"], "mode": mode, "head": pr["headRefOid"]}
        return out

    def target_commit(self, pr: int, mode: str, head: str) -> str | None:
        """The commit GitLab must run: GitHub's merge commit for CodeQL (what `Analyze (rust)` scans), else the head."""
        if not SHA_RE.match(head):
            raise Fail("GitHub gave no full head commit id")
        if mode != "codeql":
            self.git("fetch", "-q", "origin", head)
            return head
        line = self.git("ls-remote", "origin", f"refs/pull/{int(pr)}/merge").split()
        if not line:
            return None
        sha = line[0]
        self.git("fetch", "-q", "origin", sha)
        if self.git("rev-list", "--parents", "-n", "1", sha).split()[2:] != [head]:
            return None   # GitHub has not rebuilt the merge commit for this head yet: next tick
        return sha

    # -- starting
    def pipeline_jobs(self, pid) -> list:
        return self.gl("GET", f"projects/{PROJECT}/pipelines/{int(pid)}/jobs?per_page=50")

    def config_since(self) -> str:
        found = self.gl("GET", f"projects/{PROJECT}/repository/commits?ref_name=gitlab-ci-config&path=.gitlab-ci.yml&per_page=1")
        return found[0]["committed_date"]

    def reusable(self, sha: str, mode: str) -> dict | None:
        """A running, or successful and still downloadable, identical pipeline made with the current CI definition."""
        since = parse_time(self.config_since())
        job_name = "codeql-rust" if mode == "codeql" else f"dev-{mode}"
        for p in self.gl("GET", f"projects/{PROJECT}/pipelines?sha={sha}&per_page=100"):
            ref = p["ref"]
            mine = ref.startswith("ci/") if mode == "codeql" else ref.startswith("ci-dev/") and ref.endswith("--" + mode)
            if p["sha"] != sha or not mine or parse_time(p["created_at"]) < since:
                continue
            if p["status"] in RUNNING:
                return p
            if p["status"] != "success":
                continue
            jobs = [j for j in self.pipeline_jobs(p["id"]) if j["name"] == job_name and j["status"] == "success"]
            if jobs and (mode in ("lint", "build") or (jobs[0].get("artifacts_file") and (
                    not jobs[0].get("artifacts_expire_at") or parse_time(jobs[0]["artifacts_expire_at"]) > time.time() + 3600))):
                return p
        return None

    def context(self, mode):
        return UPLOAD_CONTEXT if mode == "codeql" else f"gitlab/{mode}"

    def start(self, entry: dict):
        sha = self.target_commit(entry["pr"], entry["mode"], entry["head"])
        if sha is None:
            return
        entry["sha"] = sha
        mode = entry["mode"]
        found = self.reusable(sha, mode)
        if found:
            entry.update(pipeline=found["id"], url=found["web_url"], ours=False, started=time.time(), phase="running")
            self.save()
            self.post(entry["head"], self.context(mode), "pending", f"reusing GitLab {mode} pipeline of {sha[:12]}", entry["url"])
            return
        used = self.used_minutes()
        # jobs already started may not be in GitLab's count yet
        waiting = sum(ESTIMATE[e["mode"]] for e in self.state.values() if e.get("phase") == "running" and e.get("ours"))
        if used is None or used + waiting + ESTIMATE[mode] > self.cap:
            why = "GitLab minutes unreadable" if used is None else f"GitLab allowance: {used} used, cap {self.cap}"
            self.finish(entry, "error", f"not run: {why}; GitHub's own checks apply")
            return
        ref = f"ci/gh-pr-{entry['pr']}" if mode == "codeql" else f"ci-dev/gh-pr-{entry['pr']}--{mode}"
        dst = f"refs/heads/{ref}"   # only ever a disposable CI ref on GitLab
        current = self.git("-c", "credential.helper=", "ls-remote", self.gitlab_git, dst).split()
        current = current[0] if current else ""
        if current != sha:
            self.git("-c", "credential.helper=", "push", "-q", "-o", "ci.skip", f"--force-with-lease={dst}:{current}",
                     self.gitlab_git, f"{sha}:{dst}")
        p = self.gl("POST", f"projects/{PROJECT}/pipeline", {"ref": ref})
        if p.get("sha") != sha:
            raise Fail(f"GitLab pipeline started on {str(p.get('sha'))[:12]}, not {sha[:12]}")
        entry.update(pipeline=p["id"], url=p["web_url"], ours=True, started=time.time(), phase="running")
        self.save()
        self.post(entry["head"], self.context(mode), "pending", f"GitLab {mode} running on {sha[:12]}", entry["url"])

    def finish(self, entry, state, description):
        self.post(entry["head"], self.context(entry["mode"]), state, description, entry.get("url", ""))
        entry.update(phase="done", result=state, description=description)
        if entry["mode"] == "codeql":
            entry["rerun"] = True   # `Analyze (rust)` may have ended to free its runner
        self.save()

    def rerun_deferred(self, entry) -> bool:
        """Rerun this head's `Analyze (rust)` if it failed on its first attempt. False: look again next tick."""
        head = entry["head"]
        if gh_json(f"repos/{REPO}/pulls/{int(entry['pr'])}")["head"]["sha"] != head:
            return True   # a newer head has its own run
        runs = gh_json(f"repos/{REPO}/actions/workflows/codeql.yml/runs?head_sha={head}&event=pull_request&per_page=10")
        runs = sorted(runs["workflow_runs"], key=lambda r: r["id"])
        if not runs or runs[-1]["status"] != "completed":
            return False   # not there yet, or still running: a job cannot be rerun before its run ends
        jobs = gh_json(f"repos/{REPO}/actions/runs/{int(runs[-1]['id'])}/jobs?filter=latest&per_page=100")["jobs"]
        for job in jobs:
            if job["name"] == "Analyze (rust)" and job["conclusion"] == "failure" and job["run_attempt"] == 1:
                run(["gh", "api", f"repos/{REPO}/actions/jobs/{int(job['id'])}/rerun", "-X", "POST"])
                self.log(f"reran Analyze (rust) of {head[:8]}")
        return True

    def cancel(self, entry, why):
        if entry.get("phase") != "running":
            entry["phase"] = "done"
            return
        if entry.get("ours"):
            p = self.gl("GET", f"projects/{PROJECT}/pipelines/{int(entry['pipeline'])}")
            if p["status"] in RUNNING:
                self.gl("POST", f"projects/{PROJECT}/pipelines/{int(entry['pipeline'])}/cancel")
                self.log(f"cancelled GitLab pipeline {entry['pipeline']} ({why})")
        self.finish(entry, "error", f"no result: {why}")

    # -- collecting
    def poll(self, entry):
        mode = entry["mode"]
        p = self.gl("GET", f"projects/{PROJECT}/pipelines/{int(entry['pipeline'])}")
        status = p["status"]
        if status in RUNNING:
            if time.time() - entry["started"] > TIME_LIMIT[mode]:
                if entry.get("ours"):
                    self.gl("POST", f"projects/{PROJECT}/pipelines/{int(entry['pipeline'])}/cancel")
                self.finish(entry, "error", f"GitLab {mode} timed out after {TIME_LIMIT[mode] // 60} min")
            return
        if status not in ("success", "failed"):
            self.finish(entry, "error", f"GitLab pipeline {status}: no result")
            return
        name = "codeql-rust" if mode == "codeql" else f"dev-{mode}"
        jobs = [j for j in self.pipeline_jobs(entry["pipeline"]) if j["name"] == name]
        if len(jobs) != 1:
            self.finish(entry, "error", f"GitLab pipeline has no single {name} job: no result")
            return
        job = jobs[0]
        if (job.get("commit") or {}).get("id") != entry["sha"] or p["sha"] != entry["sha"]:
            self.finish(entry, "error", "GitLab job is not for the expected commit: result refused")
            return
        if status == "failed" and job.get("failure_reason") not in (None, "script_failure"):
            self.finish(entry, "error", f"GitLab could not run the job ({job.get('failure_reason')})")
            return
        if mode == "codeql":
            self.collect_codeql(entry, job, status)
        elif mode == "test":
            self.collect_test(entry, job, status)
        else:
            ok = status == "success" and job["status"] == "success"
            self.finish(entry, "success" if ok else "failure", f"GitLab {mode} {'passed' if ok else 'FAILED'} on {entry['sha'][:12]}")

    def artifact(self, job, path) -> bytes:
        return self.gl("GET", f"projects/{PROJECT}/jobs/{int(job['id'])}/artifacts/{path}", raw=True)

    def keep(self, entry, files: dict) -> pathlib.Path:
        where = self.dir / "results" / entry["sha"] / f"{entry['mode']}-{entry['pipeline']}"
        where.mkdir(parents=True, exist_ok=True, mode=0o700)
        for name, data in files.items():
            (where / name).write_bytes(data)
        return where

    def collect_codeql(self, entry, job, status):
        if status != "success" or job["status"] != "success":
            self.finish(entry, "error", "GitLab CodeQL did not complete; GitHub runs its own scan")
            return
        sha = entry["sha"]
        raw = self.artifact(job, "codeql-rust.sarif")
        manifest_raw = self.artifact(job, "codeql-manifest.json")
        native = main_native_analysis()
        rs = sum(1 for n in self.git("ls-tree", "-r", "--name-only", sha).splitlines() if n.endswith(".rs"))
        sarif = None
        try:
            verify_analysis(sha, native["tool"]["version"], native["rules_count"], rs, json.loads(manifest_raw), raw)
            sarif = json.loads(raw)
            new = result_keys(sarif) - result_keys(gh_sarif(native["id"]))
        except (Fail, ValueError, KeyError, TypeError) as e:
            self.finish(entry, "error", f"GitLab result refused: {e}"[:139])
            return
        self.keep(entry, {"codeql-rust.sarif": raw, "codeql-manifest.json": manifest_raw})
        if new:
            self.finish(entry, "failure", f"{len(new)} result(s) not on main; not uploaded, GitHub runs its own scan")
            return
        if not self.upload:
            self.finish(entry, "success", f"GitLab CodeQL of {sha[:12]} verified, 0 new; not uploaded (upload is off)")
            return
        sarif["runs"][0]["automationDetails"] = {"id": CATEGORY + "/"}
        body = {"commit_sha": sha, "ref": f"refs/pull/{int(entry['pr'])}/merge", "tool_name": "CodeQL",
                "sarif": base64.b64encode(gzip.compress(json.dumps(sarif).encode())).decode()}
        upload = gh_json(f"repos/{REPO}/code-scanning/sarifs", "-X", "POST", stdin=json.dumps(body).encode())
        for _ in range(40):
            st = gh_json(f"repos/{REPO}/code-scanning/sarifs/{upload['id']}")["processing_status"]
            if st == "complete":
                self.finish(entry, "success", f"uploaded GitLab CodeQL of {sha[:12]}: {len(sarif['runs'][0]['results'])} results, 0 new")
                return
            if st == "failed":
                break
            time.sleep(15)
        self.finish(entry, "error", "GitHub did not accept the SARIF upload; GitHub runs its own scan")

    def collect_test(self, entry, job, status):
        names = ("COMMIT.txt", "summary.txt", "failures.txt", "cargo-exit.txt", "abnormal.txt", "SHA256SUMS")
        try:
            files = {n: self.artifact(job, f"results/{n}") for n in names}
        except Fail:
            if status != "failed":
                raise   # a passed job has its files: retry on the next tick
            try:
                self.artifact(job, "results/summary.txt")
            except Fail as e:
                if "HTTP 404" not in str(e):
                    raise
                self.finish(entry, "failure", "GitLab test failed and left no results (build error?)")
                return
            raise
        try:
            verify_results(entry["sha"], files)
        except (Fail, ValueError) as e:
            self.finish(entry, "failure" if status == "failed" else "error", f"GitLab test: no verified results ({e})"[:139])
            return
        self.keep(entry, files)
        if not self.baseline.is_file():
            self.finish(entry, "error", "GitLab test: known-failure baseline file is missing")
            return
        state, text = judge_tests(files, job["status"], self.baseline.read_text())
        self.finish(entry, state, f"{text} ({entry['sha'][:12]})")

    # -- one pass
    def tick(self) -> int:
        self.load()
        wanted = self.wanted()   # if GitHub cannot be read, nothing is cancelled or started
        errors = 0
        for key, entry in list(self.state.items()):
            want = wanted.get(key)
            if entry.get("phase") != "done" and (not want or want["head"] != entry["head"]):
                try:
                    self.cancel(entry, "superseded, closed or label removed")
                except Fail as e:
                    errors += 1
                    self.log(f"{key}: could not cancel: {e}")
            elif not want and not entry.get("rerun"):
                del self.state[key]   # so that removing and re-adding the label asks again
                self.save()
        for key, want in wanted.items():
            entry = self.state.get(key)
            if entry and entry["head"] != want["head"] and entry.get("phase") != "done":
                continue   # the old run is not cancelled yet: never two at once
            if not entry or entry["head"] != want["head"]:
                entry = self.state[key] = dict(want, phase="new", attempts=0)
            if entry["phase"] == "done":
                continue
            try:
                (self.poll if entry["phase"] == "running" else self.start)(entry)
                entry["attempts"] = 0
                self.save()
            except (Fail, OSError, ValueError, KeyError, TypeError, AttributeError, IndexError) as e:
                errors += 1
                entry["attempts"] = entry.get("attempts", 0) + 1
                self.log(f"{key}: attempt {entry['attempts']}: {type(e).__name__}: {e}")
                if entry["attempts"] >= MAX_ATTEMPTS:
                    try:
                        self.finish(entry, "error", f"gave up after {MAX_ATTEMPTS} attempts: {e}"[:139])
                    except Fail as e2:
                        self.log(f"{key}: could not report: {e2}")
                self.save()
        for key, entry in list(self.state.items()):
            if entry.get("phase") != "done" or not entry.get("rerun"):
                continue
            try:
                if self.rerun_deferred(entry):
                    entry["rerun"] = False
                    self.save()
            except (Fail, OSError, ValueError, KeyError, TypeError, AttributeError) as e:
                errors += 1
                self.log(f"{key}: could not rerun Analyze (rust): {type(e).__name__}: {e}")
        return 1 if errors else 0


def parse_time(text: str) -> float:
    return datetime.datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()


def verify_analysis(sha, cli, rules, repo_rs, manifest, sarif_bytes):
    """The GitLab artefacts really are a complete analysis of `sha` with GitHub's CodeQL version and rule set."""
    if manifest.get("sha") != sha:
        raise Fail("manifest is for another commit")
    if manifest.get("cli") != cli:
        raise Fail(f"CodeQL {manifest.get('cli')} differs from GitHub's {cli}")
    if manifest.get("suite") != "rust-code-scanning" or manifest.get("mode") != "none":
        raise Fail("wrong suite or build mode")
    if manifest.get("sarif_sha256") != hashlib.sha256(sarif_bytes).hexdigest():
        raise Fail("SARIF digest does not match the manifest")
    sarif = json.loads(sarif_bytes)
    if sarif.get("version") != "2.1.0" or len(sarif.get("runs") or []) != 1:
        raise Fail("not a single-run SARIF 2.1.0 document")
    one = sarif["runs"][0]
    driver = one["tool"]["driver"]
    if driver.get("name") != "CodeQL" or driver.get("semanticVersion") != cli:
        raise Fail("SARIF was made by another tool or version")
    count = len(driver.get("rules") or []) + sum(len(x.get("rules") or []) for x in one["tool"].get("extensions") or [])
    if count != rules:
        raise Fail(f"{count} rules, main has {rules}")
    if not one.get("invocations") or not all(i.get("executionSuccessful") is True for i in one["invocations"]):
        raise Fail("analysis did not report success")
    if not isinstance(one.get("results"), list):
        raise Fail("no results list")
    metrics = {(m.get("message") or {}).get("text"): m.get("value") for m in one.get("properties", {}).get("metricResults", [])
               if m.get("ruleId") == "rust/summary/summary-statistics"}
    seen = metrics.get("Files extracted - total user")
    if seen is None or repo_rs <= 0 or seen < 0.95 * repo_rs:
        raise Fail(f"incomplete extraction: {seen} of {repo_rs} .rs files")
    if metrics.get("Extraction errors") != 0:
        raise Fail("extraction errors reported")


def verify_results(sha, files: dict):
    if files["COMMIT.txt"].decode().strip() != sha:
        raise Fail("results are for another commit")
    sums = dict(reversed(line.split(None, 1)) for line in files["SHA256SUMS"].decode().splitlines() if line.strip())
    for name, data in files.items():
        if name != "SHA256SUMS" and sums.get(name) != hashlib.sha256(data).hexdigest():
            raise Fail(f"checksum mismatch for {name}")


def judge_tests(files: dict, job_status: str, baseline_text: str) -> tuple[str, str]:
    """success only if every test passed, or every failure is a known GitLab-environment failure and nothing crashed."""
    text = {k: v.decode("utf-8", "replace") for k, v in files.items()}
    totals = re.search(r"^passed=(\d+) failed=(\d+)$", text["summary.txt"], re.M)
    if not totals or int(totals[1]) == 0:
        return "failure", "GitLab test: no tests ran"
    passed, failed = int(totals[1]), int(totals[2])
    listed = [l for l in text["failures.txt"].splitlines() if l.strip()]
    exit_code = text["cargo-exit.txt"].strip()
    if text["abnormal.txt"].strip():
        return "failure", "GitLab test: a test program crashed or did not compile"
    new = set(listed) - set(baseline_text.splitlines())
    if new:
        return "failure", f"GitLab test FAILED: {len(new)} new failure(s), e.g. {sorted(new)[0][5:70]}"
    if failed > len(listed) or (exit_code != "0" and not listed):
        return "failure", f"GitLab test FAILED (cargo exit {exit_code}) with failures that are not listed"
    if exit_code == "0" and not listed and job_status == "success":
        return "success", f"GitLab test: all {passed} tests passed"
    if listed:
        return "success", f"GitLab test: {passed} passed, 0 new failures; {len(listed)} known GitLab-only failures"
    return "failure", "GitLab test: job failed for an unexplained reason"


def main(argv) -> int:
    if argv[:1] == ["tick"]:
        c = Coordinator()
        with open(c.dir / "lock", "w") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return 0   # the previous tick is still working
            try:
                return c.tick()
            except (Fail, OSError, ValueError, KeyError) as e:
                c.log(f"tick failed, nothing changed: {type(e).__name__}: {e}")
                return 1
    if argv[:1] == ["await"] and len(argv) == 5:
        pr, head, sha, out = argv[1:]
        answer = "scan"
        try:
            answer = await_analysis(int(pr), head, sha, pathlib.Path(out), int(os.environ.get("ATTEMPT", "1")))
        except Exception as e:  # any doubt at all: scan here
            print(f"gitlab route: {type(e).__name__}: {e}; scanning here", flush=True)
        if os.environ.get("GITHUB_OUTPUT"):
            with open(os.environ["GITHUB_OUTPUT"], "a") as f:
                f.write(f"used={'true' if answer == 'used' else 'false'}\ndefer={'true' if answer == 'defer' else 'false'}\n")
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
