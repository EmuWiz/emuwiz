# GitLab as extra compute

GitHub is the source of truth and alone controls pull requests, `main` and merging. GitLab
(`gitlab.com/emuwiz/emuwiz`, project 89748103) only adds runners. Fox (`wp-ci`) stays the
optional development tester. One coordinating machine ("Saltbox") moves work between them.

## What runs where

| Work | Runs on |
|---|---|
| Required checks, merging, `main` | GitHub |
| Rust CodeQL of a pull request | GitHub, or GitLab when the pull request is labelled `gitlab-codeql` |
| Extra full build, tests or lint | GitLab, only when labelled `gitlab-build`, `gitlab-test` or `gitlab-lint` |
| Rust CodeQL of `main`, releases | GitHub only |

Development pull requests are dispatched automatically (owner 2026-12-17): every open pull
request from this repository that is a draft, or targets an integration or stacked branch (any
base other than `main`), gets `gitlab-lint`, `gitlab-build` and `gitlab-test` without a label,
because GitHub runs no CI for it (CI runs only for pull requests into `main`). A ready pull request
into `main` is not sent again: GitHub's required CI already runs the same work. The label
`gitlab-skip` excludes one pull request; `GITLAB_ROUTE_AUTO=0` on the coordinator turns the
automatic part off. Otherwise nothing goes to GitLab unless a label asks. Add `gitlab-codeql` before pushing, or while the pull
request is still a draft: added after `Analyze (rust)` has started, GitHub scans anyway and the
GitLab minutes are wasted. Only branches of this repository are dispatched,
never forks. GitLab results other than CodeQL are advisory commit statuses and cannot
replace a required check.

## How it works

1. Every 2 minutes a timer runs `gitlab_route.py tick` on Saltbox. For each labelled open pull
   request it pushes the exact commit to a disposable GitLab ref (`ci/gh-pr-N` or
   `ci-dev/gh-pr-N--MODE`) and starts one pipeline. CodeQL runs GitHub's merge commit; the
   other jobs run the head commit. An identical running or successful pipeline is reused.
   A new head, a closed pull request or a removed label cancels the pipeline it started.
2. Results become commit statuses `gitlab/test`, `gitlab/build`, `gitlab/lint` and
   `gitlab/codeql-upload` on the head commit. Result files are kept, with their checksums
   checked, under `~/.local/state/emuwiz-gitlab-route/results/<commit>/`.
3. For CodeQL, Saltbox checks the manifest (commit, CodeQL version, suite, SARIF digest),
   the rule count and the extraction figures, compares the findings with `main`'s latest
   native analysis, and uploads the SARIF to GitHub code scanning. It uploads only when
   there is no finding that `main` does not already have.
4. The required job `Analyze (rust)` checks the labelled pull request again for itself:
   same source tree and head, `main`'s CodeQL version and rule count, no new finding,
   status posted by the repository owner. Only then does it upload that analysis as its
   own result and skip the scan. In every other case, errors included, it scans on GitHub.

GitHub holds no GitLab credential, and nothing is made public: GitLab job files stay
private, and SARIF travels only through GitHub code scanning.

## Failures

| What happened | What you see |
|---|---|
| Tests or lint failed, or a test program crashed | status `failure` |
| GitLab unreachable, runner fault, cancelled, timed out (90 to 100 minutes) | status `error` |
| Too few GitLab minutes, or the count cannot be read | status `error`, nothing started |
| CodeQL found something new, or its result was refused | status `failure` or `error`; GitHub scans itself |
| Coordinator not running | no status; `Analyze (rust)` stays failed until someone reruns it, which scans natively |

To retry a failed job on the same commit, remove the label, wait 2 minutes and add it again.

GitLab test containers lack Landlock, non-free `rar` and a few other things, so some tests
always fail there. `gitlab/test` is green when every failure is on the recorded list
(`~/emuwiz-audit-ledger/2026-12-10-gitlab-dev/`) and the description says how many. It
does not mean those tests passed; GitHub runs them for real.

## Minutes and time

50,000 compute minutes a month, charged at 0.5 per runner minute. Roughly: CodeQL 25 (about 48
minutes on a 16-core runner), tests 14, build 10, lint 6. No GitHub runner waits for GitLab: the first attempt of `Analyze (rust)`
ends red with "Waiting for GitLab", and the coordinator reruns that job when GitLab has
answered (success, failure or its own time limit). A rerun never defers, so rerunning it by
hand always scans natively if there is nothing to adopt. New jobs are refused above
48,500 (`GITLAB_ROUTE_CAP`). `gitlab-ci usage` shows the count, worked out from the job list.

## Who is trusted

A GitLab CodeQL result is only as good as the people who could alter it: the owner's GitHub
login on Saltbox, the GitLab project token or a GitLab maintainer (both can change the CI
definition on `gitlab-ci-config`), and the code of the pull request itself, which runs
inside the job as it does on GitHub. Any of them could in principle produce a clean-looking
analysis. `main` is always scanned natively, which catches that after merge, not before.

The `ci/*` and `ci-dev/*` refs on GitLab are protected (maintainers only; force pushes allowed,
which the coordinator needs). They are not deleted automatically. The project has no CI
variables; keep it that way, because pipelines on protected refs receive protected ones.

## Operating it

The coordinator is a user systemd timer on Saltbox (lingering is on), every 2 minutes, running a
copy outside the checkout. While `main` does not yet contain the adoption step, the unit sets
`GITLAB_ROUTE_UPLOAD=off`, so nothing is sent to code scanning.

- Installed copy: `~/emuwiz-audit-ledger/2026-12-13-gitlab-dispatch/gitlab_route.py`. Update it by
  hand; keep the old file under a new name.
- Units: `~/.config/systemd/user/emuwiz-gitlab-route.{service,timer}`.
- Log: `journalctl --user -u emuwiz-gitlab-route`.
- After merge: delete the `GITLAB_ROUTE_UPLOAD=off` line, then `systemctl --user daemon-reload`.
- Stop and remove: `systemctl --user disable --now emuwiz-gitlab-route.timer`, delete the two unit
  files, `systemctl --user daemon-reload`.
- Tests: `python3 -B scripts/test_gitlab_route.py` (no network).
- GitLab CI definition: branch `gitlab-ci-config` on GitLab. Token and its renewal:
  `~/.config/emuwiz-gitlab-token`, `gl-rotate`; never print it.

## Which pull requests reach this

Rust CodeQL no longer runs per pull request: main scans every push and a release needs that
scan. Only a pull request that already carries `gitlab-codeql` when it is pushed or opened runs
`Analyze (rust)` (adding the label later takes effect on the next push). Use it for a change
that should be Rust-scanned before merge, such as a release branch. Main pushes are not sent to
GitLab: GitHub's own main scan is the reference GitLab results are compared with.
