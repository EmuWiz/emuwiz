#!/usr/bin/env bash
# Decide which non-Rust CodeQL languages a pull request needs analysed.
# Prints one "<language>=true|false" line each for c-cpp, javascript-typescript
# and python (Actions is always analysed; Rust has codeql-rust-relevant.sh).
# A language is skipped only when NO changed path could hold its source:
# an empty list, a change to the CodeQL setup, an extensionless file (scripts
# here are often Python without .py) or anything unrecognised scans everything.
# Main pushes, merge groups and the weekly schedule always scan every language.
set -euo pipefail

decide() {
  local c=false js=false py=false path lower base
  if (($# == 0)); then c=true js=true py=true; fi
  for path in "$@"; do
    lower=$(printf '%s' "$path" | tr '[:upper:]' '[:lower:]')
    base=${lower##*/}
    case "$lower" in
      .github/workflows/codeql.yml|scripts/codeql-*|.github/codeql/*)
        c=true js=true py=true; continue ;;
    esac
    if [[ "$base" != *.* ]]; then
      # Extensionless: could be a Python or shell script, or a C header-like file.
      c=true js=true py=true; continue
    fi
    case "$base" in
      *.c|*.h|*.cc|*.cpp|*.cxx|*.c++|*.hh|*.hpp|*.hxx|*.h++|*.inl|*.ipp|*.tcc|*.ii|*.i|makefile|*.mk|cmakelists.txt|*.cmake|meson.build)
        c=true ;;
      *.py|*.pyi|*.pyw|requirements*.txt|pyproject.toml|setup.cfg|setup.py|pipfile*|poetry.lock)
        py=true ;;
      *.js|*.cjs|*.mjs|*.jsx|*.ts|*.mts|*.cts|*.tsx|*.vue|*.svelte|*.html|*.htm|*.xhtml|*.json|*.jsonc|*.yml|*.yaml|*.xml|*.hbs|*.ejs|*.njk|package.json|package-lock.json|*.lock)
        js=true ;;
      # Rust, Markdown, data, images and fixtures: no source for these three languages.
      *.rs|*.md|*.toml|*.png|*.svg|*.jpg|*.jpeg|*.gif|*.ico|*.txt|*.log|*.sql|*.sh|*.bash|*.csv|*.tsv|*.dat|*.chd|*.cue|*.bin|*.iso|*.rar|*.zip|*.7z|*.gz|*.xz|*.zst|*.stderr|*.stdout|*.trace|*.jsonl|*.pnach|*.uae|*.orig|*.install|*.desktop|*.service|*.ini|*.cfg|*.conf|*.patch|*.diff|*.ips|*.bps|*.ups|*.xdelta|*.gitignore|*.gitattributes|*.ttf|*.otf|*.wav|*.ogg|*.license)
        ;;
      *)
        # Unknown extension: when unsure, scan.
        c=true js=true py=true ;;
    esac
  done
  printf 'c-cpp=%s\njavascript-typescript=%s\npython=%s\n' "$c" "$js" "$py"
}

self_test() {
  local fail=0 want got
  check() { # want, then paths
    want=$1; shift
    got=$(decide "$@" | tr '\n' ' ')
    [[ $got == "$want" ]] || { echo "self-test FAILED: [$*] gave '$got', want '$want'" >&2; fail=1; }
  }
  check 'c-cpp=false javascript-typescript=false python=false ' crates/archivefs-gui/src/gui_v2/pages.rs docs/X.md Cargo.lock.md
  check 'c-cpp=true javascript-typescript=true python=true '
  check 'c-cpp=true javascript-typescript=false python=false ' crates/archivefs-core/src/sram_provenance/observer.c crates/a/src/lib.rs
  check 'c-cpp=false javascript-typescript=false python=true ' scripts/test_ci_gate.py
  check 'c-cpp=false javascript-typescript=true python=false ' scripts/ci-notify.cjs
  check 'c-cpp=false javascript-typescript=true python=false ' .github/workflows/ci.yml
  check 'c-cpp=true javascript-typescript=true python=true ' scripts/emuwiz-cargo-retire
  check 'c-cpp=true javascript-typescript=true python=true ' .github/workflows/codeql.yml
  check 'c-cpp=true javascript-typescript=true python=true ' scripts/codeql-pr-languages.sh
  check 'c-cpp=true javascript-typescript=true python=true ' assets/thing.weird
  check 'c-cpp=false javascript-typescript=true python=false ' Cargo.lock
  check 'c-cpp=true javascript-typescript=false python=false ' DOCS/HEADER.H
  ((fail == 0)) && echo "self-test passed"
  return "$fail"
}

if [[ "${1:-}" == --self-test ]]; then
  self_test
else
  decide "$@"
fi
