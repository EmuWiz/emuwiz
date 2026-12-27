#!/usr/bin/env bash
# Personal development bundle: emuwiz + emuwiz-cli built with the personal-dev profile
# (incremental, no debug info) from ONE exact commit, packaged in the same folder shape
# install.sh expects (bin/, install.sh, BUILD_INFO.txt with source_commit, SHA256SUMS,
# manifest.json), and copied out of the Cargo target into --out. Not a release: no SBOM,
# no xz, no reproducibility build. Never installs and never starts the built programs.
#
#   scripts/personal-bundle.sh --out DIR [--commit FULL_40_CHAR_SHA]
#
# Refuses a dirty tree (tracked or untracked changes) and a HEAD that differs from
# --commit. Run it from the standing incremental build worktree so the target persists.
set -euo pipefail

root="$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
out="" want=""
while (($#)); do
  case "$1" in
    --out) (($# >= 2)) || { echo "--out needs a folder" >&2; exit 2; }; out=$2; shift 2 ;;
    --commit) (($# >= 2)) || { echo "--commit needs a full SHA" >&2; exit 2; }; want=$2; shift 2 ;;
    -h|--help) sed -n 2,11p "$0"; exit 0 ;;
    *) echo "personal-bundle: unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$out" ] || { echo "personal-bundle: --out DIR is required" >&2; exit 2; }
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac
cd "$root"

head=$(git rev-parse HEAD)
if [ -n "$want" ]; then
  [[ $want =~ ^[0-9a-f]{40}$ ]] || { echo "personal-bundle: --commit must be a full 40-character SHA" >&2; exit 2; }
  [ "$want" = "$head" ] || { echo "personal-bundle: refusing: checked out $head, asked for $want" >&2; exit 3; }
fi
if [ -n "$(git status --porcelain --untracked-files=all)" ]; then
  echo "personal-bundle: refusing: the working tree is not clean (the bundle must be exactly commit $head)" >&2
  exit 3
fi

start=$(date +%s)
# The integration build is the one build the owner's next install waits for: it takes the
# next free slot and is not overtaken by ordinary builds (existing cargo-iso priority queue).
EMUWIZ_CARGO_PRIORITY=1 scripts/cargo-iso --incremental build --locked --profile personal-dev -p archivefs-gui -p archivefs-cli --bins
target=$(scripts/cargo-iso --print-target | sed -n 's/^target: *//p')
[ -n "$target" ] && [ -d "$target/personal-dev" ] || { echo "personal-bundle: no personal-dev target found" >&2; exit 4; }
built=$(date +%s)

# The tree must still be the same commit after the build (no generated or edited files).
[ "$(git rev-parse HEAD)" = "$head" ] && [ -z "$(git status --porcelain --untracked-files=all)" ] \
  || { echo "personal-bundle: the tree changed during the build; refusing to package" >&2; exit 3; }

dest="$out/${head:0:12}"
mkdir -p "$dest"
python3 -I scripts/release/package_release.py package \
  --gui "$target/personal-dev/emuwiz" --cli "$target/personal-dev/emuwiz-cli" \
  --source-root "$root" --output-root "$dest" \
  --build-profile personal-dev --require-clean
folder=$(ls -1d "$dest"/emuwiz-*-linux-* | head -n1)
python3 -I scripts/release/package_release.py verify "$folder"
tar -C "$dest" -c "$(basename "$folder")" | gzip -1 > "$dest/$(basename "$folder").tar.gz"
(cd "$dest" && sha256sum "$(basename "$folder").tar.gz" > "$(basename "$folder").tar.gz.sha256")
end=$(date +%s)
echo "personal-bundle: commit $head"
echo "personal-bundle: folder $folder"
echo "personal-bundle: build $((built - start))s, package $((end - built))s, total $((end - start))s"
echo "personal-bundle: carries no software inventory (SBOM) and no release-candidate security validation; for personal testing only. Gold candidates use the GitLab/GitHub release route."
