#!/usr/bin/env bash
# Tests for scripts/affected-crates.py on a throwaway workspace under /tmp: crates a <- b <- c
# (b depends on a; c has a dev-dependency on b). It builds nothing and deletes nothing.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
tool="$here/affected-crates.py"
tmp=$(mktemp -d /tmp/emuwiz-affected-test.XXXXXX)
case "$tmp" in /tmp/emuwiz-affected-test.??????) ;; *) echo "unexpected test directory: $tmp" >&2; exit 2 ;; esac
# Nothing is deleted here: the folder is left under /tmp for the system's own clean-up (no recursive delete in this script).
echo "test workspace: $tmp"
pass=0; fail=0
ok() { pass=$((pass + 1)); echo "ok   - $1"; }
bad() { fail=$((fail + 1)); echo "FAIL - $1" >&2; }
check() { local name=$1; shift; if "$@" >/dev/null 2>&1; then ok "$name"; else bad "$name"; fi; }

cd "$tmp" || exit 2
git init -q -b main . && git config user.email t@localhost && git config user.name t
mkdir -p crates/a/src crates/b/src crates/c/src docs
printf '[workspace]\nmembers = ["crates/*"]\nresolver = "2"\n' > Cargo.toml
printf '[package]\nname = "a"\nversion = "0.1.0"\nedition = "2021"\n' > crates/a/Cargo.toml
printf '[package]\nname = "b"\nversion = "0.1.0"\nedition = "2021"\n[dependencies]\na = { path = "../a" }\n' > crates/b/Cargo.toml
printf '[package]\nname = "c"\nversion = "0.1.0"\nedition = "2021"\n[dev-dependencies]\nb = { path = "../b" }\n' > crates/c/Cargo.toml
for x in a b c; do echo "// $x" > crates/$x/src/lib.rs; done
echo doc > docs/notes.md; echo lock > Cargo.lock
git add -A && git commit -q -m base
change() { echo "// $RANDOM" >> "$1"; git add -A && git commit -q -m change; }
run() { python3 -I "$tool" --root "$tmp" --base "$1" --head HEAD; }

base=$(git rev-parse HEAD)
change crates/a/src/lib.rs
out=$(run "$base"); rc=$?
check "a change in the bottom crate affects a, b and c" test "$rc" = 0 -a "$(grep -c '^cargo-args: -p a -p b -p c$' <<<"$out")" = 1
check "the reason names the dependency" grep -q 'b: depends on a' <<<"$out"
check "it says it is not a full run" grep -q 'NOT a full run' <<<"$out"
git reset -q --hard "$base"
change crates/c/src/lib.rs
out=$(run "$base"); rc=$?
check "a change in the top crate affects only c" test "$rc" = 0 -a "$(grep -c '^cargo-args: -p c$' <<<"$out")" = 1
git reset -q --hard "$base"
change crates/b/src/lib.rs
out=$(run "$base"); rc=$?
check "a change in the middle crate affects b and c, not a" test "$rc" = 0 -a "$(grep -c '^cargo-args: -p b -p c$' <<<"$out")" = 1
git reset -q --hard "$base"
change docs/notes.md
run "$base" >/dev/null; check "documents only: no crate affected (exit 4)" test "$?" = 4
git reset -q --hard "$base"
change Cargo.lock
out=$(run "$base"); rc=$?
check "a lockfile change needs a full run (exit 3)" test "$rc" = 3
check "it says a full run is needed" grep -q 'needs a FULL run' <<<"$out"

git reset -q --hard "$base"
printf '[package]\nname = "a"\nx = {\n  y = 1,\n}\n[bad' > crates/a/Cargo.toml; git add -A; git commit -q -m broken
out=$(run "$base"); rc=$?
check "an unreadable manifest defaults to a full run (exit 3)" test "$rc" = 3
check "it says why" grep -q 'cannot interpret' <<<"$out"

echo; echo "affected-crates tests: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
