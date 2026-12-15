#!/usr/bin/env bash
# Decide whether a pull request needs the CodeQL Rust analysis.
# Prints "false" only when EVERY changed path lies outside the Rust build:
# not under crates/, .github/, .cargo/ or scripts/, not a Rust, Cargo, TOML or
# toolchain file, and its file name appears in no Rust source (include_str!,
# include_bytes! and #[path] can pull any file into the program, e.g.
# docs/GAME_RECOVERY_ENGINE.md; the repo has no directory embeds). Anything
# else, an empty list or an error prints "true": when unsure, scan. Other
# languages are always analysed, and main is fully scanned on every push.
set -euo pipefail

relevant() {
  local path needle lower
  (($# == 0)) && { echo true; return; }
  for path in "$@"; do
    lower=$(printf '%s' "$path" | tr '[:upper:]' '[:lower:]')
    case "$lower" in
      # Pictures cannot hold Rust, and cannot be include_str!'d.
      crates/*/assets/*.png|crates/*/assets/*.jpg|crates/*/assets/*.jpeg) continue ;;
      crates/*|.github/*|.cargo/*|scripts/*|cargo.*|*/cargo.*|rust-toolchain*|*.rs|build.rs|*/build.rs) echo true; return ;;
      *.toml|*.lock) echo true; return ;;
    esac
    # A Rust source can only reach a file outside crates/ through a relative
    # path, so the text names at least its folder and file ("docs/X.md",
    # "../README.md" for a top-level file).
    if [[ $path == */* ]]; then needle=${path%/*}; needle=${needle##*/}/${path##*/}; else needle=../$path; fi
    if git grep -qF -- "$needle" -- '*.rs'; then echo true; return; fi
  done
  echo false
}

self_test() {
  local want got case_ fail=0
  while IFS='|' read -r want case_; do
    # shellcheck disable=SC2086
    got=$(relevant $case_)
    [[ $got == "$want" ]] || { echo "self-test FAILED: [$case_] gave $got, want $want" >&2; fail=1; }
  done <<'CASES'
false|docs/SOME_UNREFERENCED_NOTE_FOR_SELF_TEST.md
false|research/atlas/ORACLE_SELF_TEST_UNREFERENCED.md
true|docs/GAME_RECOVERY_ENGINE.md
true|crates/archivefs-core/README.md
false|crates/archivefs-gui/assets/hero.jpg
true|crates/archivefs-gui/assets/hero.jpg crates/archivefs-gui/src/lib.rs
true|crates/archivefs-gui/assets/thing.svg
true|Cargo.lock
true|crates/archivefs-core/src/lib.rs
true|.github/workflows/ci.yml
true|scripts/ci_gate.py
true|crates/archivefs-core/build.rs
true|docs/x/Cargo.toml
false|docs/research/x/ORACLE_SELF_TEST_UNREFERENCED.c
false|docs/research/universal-memory-atlas/README.md
false|README.md
true|docs/a.md Cargo.toml
true|
CASES
  ((fail == 0)) && echo "codeql-rust-relevant self-test passed"
  return $fail
}

if [[ ${1:-} == --self-test ]]; then self_test; exit; fi
relevant "$@"
