#!/usr/bin/env bash
# Classify paths for CI. Prints one tier:
#   docs       only documentation that no Rust source includes: no code checks
#   gui, core  one crate's ordinary Rust; that crate's tests
#   code       any other change made only of Rust source or tests of the core,
#              gui and cli crates: every code check of the full tier, without
#              the packaging, installer, maintenance and reproducibility jobs
#   full       everything else: anything not named here, so when unsure, full
# Risk words (write, rename, restore, ...) keep a change off gui and core.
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

# Rust files that a packaging, installer or reproducibility check depends on.
# A change to one keeps the full tier instead of code. Exact paths only.
# scripts/test_classify_ci_changes.py searches the tree for such dependencies
# and fails the PR when one is missing here or a listed file no longer exists.
PACKAGING_SOURCES=(
  # The programs the release ships, and the aliases the installer makes.
  # package_release.py records emuwiz.rs as the GUI entry point.
  crates/archivefs-cli/src/main.rs
  crates/archivefs-cli/src/bin/emuwiz-r2.rs
  crates/archivefs-gui/src/bin/emuwiz.rs
  crates/archivefs-gui/src/bin/emuwiz-gui.rs
  crates/archivefs-gui/src/bin/emuwiz-v2.rs
  crates/archivefs-gui/src/bin/archivefs-gui.rs
  # scripts/qa/upgrade-preflight-selftest.sh (installer tests, assets suite)
  # reads the newest schema number from its MIGRATIONS list.
  crates/archivefs-core/src/database.rs
  # Holds the test-only hook that packaging refuses in a shipped binary
  # (TEST_ONLY_HOOK_MARKERS in scripts/release/package_release.py).
  crates/archivefs-core/src/dat/rename_apply/writer_gate.rs
  # Embeds the observer library that build.rs compiles during the build, so
  # it is an input to the byte-for-byte reproducibility comparison.
  crates/archivefs-core/src/sram_provenance/capture.rs
  crates/archivefs-core/src/sram_provenance/tests.rs
  # Embeds the build label and commit that crates/archivefs-gui/build.rs records.
  crates/archivefs-gui/src/build_identity.rs
)

# The code tier needs every path to be a plain .rs file below src/ or tests/ of
# a crate listed here and none of them a packaging source. Each path is matched
# whole: dots are allowed only in the extension, so no ".." or hidden file.
# Documentation that nothing builds, tests or packages: every path is a page or
# picture under docs/ or an agent rule file, and no Rust source includes it (the CodeQL relevance
# script decides that). README.md and CHANGELOG.md are not here: the version
# check reads them.
docs_only() {
  local path
  for path in "$@"; do
    [[ "$path" =~ ^(docs/[A-Za-z0-9_./-]+\.(md|png|jpg|jpeg)|AGENTS\.md|CLAUDE\.md)$ && "$path" != *..* ]] || return 1
  done
  [[ $(bash "$(dirname "${BASH_SOURCE[0]}")/codeql-rust-relevant.sh" "$@") == false ]]
}

code_or_full() {
  local path source
  for path in "$@"; do
    # Pictures a crate embeds need the code checks, not the packaging jobs.
    [[ "$path" =~ ^crates/archivefs-(core|gui|cli)/assets/[A-Za-z0-9_/-]+\.(png|jpg|jpeg)$ && "$path" != *//* ]] &&
      continue
    # Nor does documentation beside the code, unless something builds it in.
    docs_only "$path" && continue
    [[ "$path" =~ ^crates/archivefs-(core|gui|cli)/(src|tests)/[A-Za-z0-9_/-]+\.rs$ && "$path" != *//* ]] ||
      { echo full; return; }
    for source in "${PACKAGING_SOURCES[@]}"; do
      [[ "$path" != "$source" ]] || { echo full; return; }
    done
  done
  echo code
}

if docs_only "$@"; then
  echo docs
  exit 0
fi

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
      code_or_full "$@"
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
      code_or_full "$@"
      exit 0
      ;;
  esac
done

if [[ "$saw_gui" == true && "$saw_core" == true ]]; then
  code_or_full "$@"
elif [[ "$saw_core" == true ]]; then
  echo core
else
  echo gui
fi
