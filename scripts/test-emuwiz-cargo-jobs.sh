#!/usr/bin/env bash
# Tests for scripts/emuwiz-cargo-jobs. Run it ONLY through
#   scripts/test-emuwiz-cargo-jobs.sh [other checkouts...]
# which starts itself again in a sandbox: the whole disk read-only, /tmp a private memory
# filesystem, no network, its own process list. It builds nothing and removes nothing.
set -u
here=$(cd "$(dirname "$0")" && pwd -P)
if [ "${1:-}" != --inside ]; then
  exec bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --unshare-net --unshare-pid \
    --die-with-parent --chdir "${here%/*}" bash "$here/${0##*/}" --inside "$@"
fi
shift
[ "$(findmnt -no FSTYPE /tmp)" = tmpfs ] && [ ! -w "$here" ] && [ ! -w "$HOME" ] || { echo "not in the sandbox" >&2; exit 3; }
pass=0 fail=0
is() { if [ "$2" = "$3" ]; then pass=$((pass + 1)); echo "ok   - $1"; else fail=$((fail + 1)); echo "FAIL - $1: got '$2', expected '$3'" >&2; fi; }
export HOME=/tmp/home EMUWIZ_TARGET_ROOT=/tmp/emuwiz-cargo-targets
mkdir -p /tmp/home/.cargo/bin /tmp/first "$EMUWIZ_TARGET_ROOT" /tmp/other /tmp/log
ln -s "$here/emuwiz-cargo-jobs" /tmp/first/cargo
cat >/tmp/home/.cargo/bin/cargo <<'E'
#!/usr/bin/env bash
{ echo "jobs=${CARGO_BUILD_JOBS-unset}"; echo "make=${MAKEFLAGS-}${MFLAGS-}${CARGO_MAKEFLAGS-}"; echo "args=$*"; } >"/tmp/log/${CALL:-last}"
if [ -n "${BARRIER:-}" ]; then
  touch "/tmp/log/at.$BARRIER"; n=0
  until [ -e /tmp/log/at.one ] && [ -e /tmp/log/at.two ]; do n=$((n + 1)); [ "$n" -lt 400 ] || exit 9; sleep 0.05; done
fi
if [ -n "${NEST:-}" ]; then n=$NEST; unset NEST; CALL=nested eval "$n"; fi
exit "${EXIT:-0}"
E
chmod +x /tmp/home/.cargo/bin/cargo
export PATH=/tmp/first:/tmp/home/.cargo/bin:/usr/bin:/bin
unset CARGO_BUILD_JOBS EMUWIZ_CARGO EMUWIZ_CARGO_JOBS EMUWIZ_CARGO_SLOT MAKEFLAGS MFLAGS CARGO_MAKEFLAGS CARGO_TARGET_DIR
most=8; [ "$(nproc)" -lt 8 ] && most=$(nproc)
got() { sed -n "s/^$1=//p" "/tmp/log/${2:-last}"; }
# A checkout: through its own cargo-iso, whatever its age.
checkout() {
  local w=$1 n=$2
  cd "$w" || return
  scripts/cargo-iso check >/dev/null 2>/tmp/err; is "$n: builds" $? 0
  is "$n: no setting" "$(got jobs)" "$most"
  CARGO_BUILD_JOBS=24 scripts/cargo-iso check >/dev/null 2>&1; is "$n: 24 is lowered" "$(got jobs)" "$most"
  CARGO_BUILD_JOBS=3 scripts/cargo-iso check >/dev/null 2>&1; is "$n: 3 is kept" "$(got jobs)" 3
  scripts/cargo-iso test -j 24 --lib -- -j 24 >/dev/null 2>&1; is "$n: -j 24 is lowered, the test's own is not" "$(got args)" "test -j $most --lib -- -j 24"
  EXIT=7 scripts/cargo-iso check >/dev/null 2>&1; is "$n: cargo's exit status" $? 7
  NEST='scripts/cargo-iso check -j 24' CARGO_BUILD_JOBS=24 scripts/cargo-iso check >/dev/null 2>&1
  is "$n: a nested cargo-iso" "$(got jobs nested) $(got args nested)" "$most check -j $most"
  NEST='scripts/cargo-iso check' CARGO_BUILD_JOBS=2 scripts/cargo-iso check >/dev/null 2>&1
  is "$n: a nested cargo-iso keeps a lower setting" "$(got jobs nested)" 2
}
checkout "${here%/*}" "new checkout"
i=0; for w in "$@"; do i=$((i + 1)); checkout "$w" "${w##*/}"; done
cd "${here%/*}" || exit 3
for j in 0 -1 default 9x 008 99999999999999999999; do
  CARGO_BUILD_JOBS=$j cargo check 2>/dev/null; is "CARGO_BUILD_JOBS=$j" "$(got jobs)" "$most"
done
cargo check 2>/tmp/err; is "quiet when nothing is lowered" "$(cat /tmp/err)" ""
CARGO_BUILD_JOBS=20 cargo check 2>/tmp/err; is "says what it lowered" "$(grep -c "at most $most" /tmp/err)" 1
line() { cargo "$@" 2>/dev/null; got args; }
is "-jN" "$(line build -j24)" "build -j$most"
is "-j=N" "$(line build -j=24)" "build -j$most"
is "--jobs N" "$(line build --jobs 24)" "build --jobs $most"
is "--jobs=N" "$(line build --jobs=24)" "build --jobs=$most"
is "-vjN" "$(line build -vj24)" "build -vj$most"
is "-j default" "$(line build -j default)" "build -j $most"
is "-j 2 is kept" "$(line build -j 2)" "build -j 2"
is "--config cannot raise it" "$(line build --config build.jobs=24)" "build -j $most --config build.jobs=24"
is "--config before the command" "$(line +stable --config=build.jobs=24 test --lib)" "+stable --config=build.jobs=24 test -j $most --lib"
is "--config with its own -j" "$(line build --config x=1 -j 2)" "build --config x=1 -j 2"
is "-p takes a value" "$(line test -p jobs -pj24 -F j24)" "test -p jobs -pj24 -F j24"
is "a program's arguments" "$(line run x -j 24)" "run x -j 24"
is "other commands" "$(line metadata --config a=1)" "metadata --config a=1"
MAKEFLAGS=-j24 CARGO_MAKEFLAGS=-j24 cargo check; is "a make's job server is not used" "$(got make)" ""
NEST='CARGO_MAKEFLAGS=-j8 cargo check' cargo check; is "an outer build's job server is" "$(got make nested)" "-j8"
# Two builds at once, one in an old checkout if given, each with the limit, in both slots.
old=${1:-${here%/*}}
(cd "$old" && CALL=one BARRIER=one CARGO_BUILD_JOBS=24 scripts/cargo-iso check >/dev/null 2>&1) & a=$!
(CALL=two BARRIER=two scripts/cargo-iso check >/dev/null 2>&1) & b=$!
wait $a; ra=$?; wait $b; rb=$?
is "two builds at once" "$ra$rb" 00
is "each has the limit" "$(got jobs one) $(got jobs two)" "$most $most"
# Anything that is not EmuWiz is untouched.
cd /tmp/other || exit 3
CARGO_BUILD_JOBS=24 MAKEFLAGS=-j24 cargo build -j 24 --config build.jobs=24; is "another project is untouched" "$(got jobs) $(got make) $(got args)" "24 -j24 build -j 24 --config build.jobs=24"
cargo build; is "another project without a setting" "$(got jobs)" unset
CARGO_TARGET_DIR=/mnt/x/emuwiz-cargo-targets/y cargo build; is "an EmuWiz target from elsewhere" "$(got jobs)" "$most"
PATH=/tmp/first:/usr/bin:/bin cargo build 2>/dev/null; is "no cargo behind it" $? 127
echo; echo "emuwiz-cargo-jobs tests: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
