#!/usr/bin/env bash
# Classify paths for the CI fast tier. Anything outside the explicit Rust
# source areas, or matching a preservation/write boundary, gets full CI.
# A crate's own integration tests (tests/*.rs) select that crate's tier: they
# can change a test, never production behaviour, and the tier runs them. The
# risk words below still apply to their names.
set -euo pipefail

if (($# == 0)); then
  echo "usage: $0 <changed-path>..." >&2
  exit 2
fi

# Exact GUI files that only declare navigation cards. Their names contain a
# risk word (mods_patches.rs matches *patch*), but they hold no file, process
# or core calls. scripts/test_classify_ci_changes.py fails the PR if one of
# them gains anything beyond egui, routes and card definitions. Exact paths
# only: a new or renamed file still gets the risk rules below.
NAVIGATION_ONLY=(
  crates/archivefs-gui/src/gui_v2/mods_patches.rs
)

saw_gui=false
saw_core=false
for path in "$@"; do
  for nav in "${NAVIGATION_ONLY[@]}"; do
    if [[ "$path" == "$nav" ]]; then
      saw_gui=true
      continue 2
    fi
  done

  lower=$(printf '%s' "$path" | tr '[:upper:]' '[:lower:]')

  case "$lower" in
    *filesystem*|*/fs/*|*/fs.rs|*atomic*|*rename*|*install*|*repair*|*undo*|*history*|*journal*|*transaction*|*write*|*apply*|*rom*|*patch*|*mount*|*preserv*|*rollback*|*delete*|*remove*|*restore*|*cue*|*chd*|*cleanup*|*stage*|*publish*|*convert*|*extract*|*replace*|*copy*|*move*|*truncate*|*symlink*)
      echo full
      exit 0
      ;;
  esac

  case "$path" in
    crates/archivefs-gui/src/*.rs|crates/archivefs-gui/src/**/*.rs|crates/archivefs-gui/tests/*.rs)
      saw_gui=true
      ;;
    crates/archivefs-core/src/*.rs|crates/archivefs-core/src/**/*.rs|crates/archivefs-core/tests/*.rs)
      saw_core=true
      ;;
    *)
      echo full
      exit 0
      ;;
  esac
done

if [[ "$saw_gui" == true && "$saw_core" == true ]]; then
  echo full
elif [[ "$saw_core" == true ]]; then
  echo core
else
  echo gui
fi
