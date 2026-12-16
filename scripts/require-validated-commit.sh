#!/usr/bin/env bash
# Refuse to release or install a commit that GitHub has not fully validated:
# `CI gate` and `Analyze (rust)` must each have succeeded on exactly this commit.
# A skipped, cancelled, missing or running check is a refusal. So is a serious
# CodeQL result that is not in the baseline (scripts/codeql_release_gate.py).
#
# usage: scripts/require-validated-commit.sh <40-character commit id>
set -euo pipefail

[[ ${1:-} =~ ^[0-9a-f]{40}$ ]] || { echo "usage: $0 <full commit id>" >&2; exit 2; }
repo=${GITHUB_REPOSITORY:-EmuWiz/emuwiz}
failed=0
for name in 'CI gate' 'Analyze (rust)'; do
  found=$(gh api --method GET "repos/$repo/commits/$1/check-runs" -f check_name="$name" -f filter=all -f per_page=100 \
    --jq '[.check_runs[] | select(.app.slug == "github-actions" and .conclusion == "success")] | length')
  if ((found > 0)); then
    echo "$name: succeeded on $1"
  else
    echo "$name: no successful run on $1" >&2
    failed=1
  fi
done
if ((!failed)); then
  python3 -I "$(dirname "$0")/codeql_release_gate.py" check "$1" || exit 1
fi
if ((failed)); then
  echo "Run it on this commit: push a branch or tag there, then 'gh workflow run ci.yml' and 'gh workflow run codeql.yml' with --ref <that ref>." >&2
  exit 1
fi
