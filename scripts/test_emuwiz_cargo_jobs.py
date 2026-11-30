#!/usr/bin/python3 -I
# Tests for scripts/emuwiz-cargo-jobs: scripts/test_emuwiz_cargo_jobs.py [other checkouts...]
# It starts itself again in a sandbox: the whole disk read-only, /tmp and /run/lock private
# memory filesystems, no network, its own process list. It builds nothing, uses a fake
# cargo, and stops only processes it started.
import fcntl, os, shutil, signal, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.realpath(__file__)); TOP = os.path.dirname(HERE)
LAUNCHER = os.environ.get("LAUNCHER_UNDER_TEST", HERE + "/emuwiz-cargo-jobs")
if sys.argv[1:2] != ["--inside"]:
    mem = tempfile.NamedTemporaryFile(prefix="meminfo-", delete=False).name  # the sandbox's /proc/meminfo
    with open(mem, "w") as f: f.write("MemAvailable: 209715200 kB\n")
    def box(fake, *args): return ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run/lock", *fake,
        "--ro-bind", LAUNCHER, "/tmp/launcher", "--ro-bind", os.path.realpath(__file__), "/tmp/tests.py", "--unshare-net", "--unshare-pid",
        "--die-with-parent", "--chdir", "/tmp", "--setenv", "TOP_CHECKOUT", os.environ.get("TOP_CHECKOUT", TOP), "/usr/bin/python3", "-I", "/tmp/tests.py", "--inside", *args]
    if subprocess.call(box([], "own-list")): sys.exit(1)
    os.execvp("bwrap", box(["--bind", mem, "/proc/meminfo", "--bind", mem, "/tmp/meminfo"], *sys.argv[1:]))
TOP = os.environ["TOP_CHECKOUT"]; OLD = sys.argv[2:]
assert not os.access(TOP, os.W_OK) and not os.access("/home", os.W_OK), "not in the sandbox"
SLOTS = os.environ.get("SLOTS_UNDER_TEST", "/run/lock/emuwiz-cargo-jobs"); OLDDIR = "/run/lock/emuwiz-cargo-build-slots"; MOST = min(8, os.cpu_count())
passed = failed = 0
def ok(name, got, want=True):
    global passed, failed
    if got == want: passed += 1; print("ok   -", name)
    else: failed += 1; print(f"FAIL - {name}: got {got!r}, expected {want!r}")
for d in ("first", "real", "log", "targets/emuwiz-cargo-targets", "other"): os.makedirs("/tmp/" + d)
os.symlink("/tmp/launcher", "/tmp/first/cargo")
with open("/tmp/real/cargo", "w") as f: f.write(r'''#!/bin/bash
n=/tmp/log/$CALL
{ echo "jobs=${CARGO_BUILD_JOBS-unset}"; echo "make=${MAKEFLAGS-}${CARGO_MAKEFLAGS-}"; echo "args=$*"; } > "$n.out"
echo $$ > "$n.pid"
trap 'echo TERM > "$n.sig"; exit 143' TERM
trap 'echo INT > "$n.sig"; exit 130' INT
touch "$n.run"
case "${ROLE:-}" in
  compile) /tmp/real/rustc -I -c "import time; b = bytearray(${ALLOC:-0} << 20); b[::4096] = b'x' * len(b[::4096]); open('$n.up', 'w'); time.sleep(60)" & kid=$! ;;
  tests) /tmp/t/deps/archivefs_core-1 60 & kid=$!; touch "$n.up" ;;
esac
trap '[ -z "${kid:-}" ] || kill $kid' EXIT
if [ -n "${DAEMON:-}" ]; then (trap - TERM; exec setsid sleep 30) >/dev/null 2>&1 & fi
if [ -n "${NEST:-}" ]; then c=$NEST; unset NEST; CALL=$CALL.nested bash -c "$c"; echo $? > "$n.nestrc"; fi
if [ -n "${HOLD:-}" ]; then while [ ! -e "$n.go" ]; do sleep 0.05; done; fi
touch "$n.end"; exit "${EXIT:-0}"
''')
os.chmod("/tmp/real/cargo", 0o755); os.chmod("/tmp/launcher", 0o755) if os.access("/tmp/launcher", os.W_OK) else None
num = 0
def start(cmd, cwd=TOP, home="/tmp/homeA", **kw):
    global num; num += 1; call = f"c{num}"
    os.makedirs(home, exist_ok=True)
    e = {"PATH": "/tmp/first:/tmp/real:/usr/bin:/bin", "HOME": home, "EMUWIZ_TARGET_ROOT": "/tmp/targets/emuwiz-cargo-targets", "CALL": call,
         "EMUWIZ_CARGO_LOW_DEBUG": "0", **{k: v for k, v in kw.items() if v is not None}}
    p = subprocess.Popen(cmd, cwd=cwd, env=e, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
    p.call = call; return p
def there(p, what): return os.path.exists(f"/tmp/log/{p.call}.{what}")
def until(f, sec=15):
    end = time.time() + sec
    while time.time() < end:
        if f(): return True
        time.sleep(0.02)
    return bool(f())
def out(call, key):
    try: return next(l[len(key) + 1:] for l in open(f"/tmp/log/{call}.out").read().split("\n") if l.startswith(key + "="))
    except OSError: return None
def go(*ps):
    for p in ps: open(f"/tmp/log/{p.call}.go", "w").close()
def done(p, sec=20):
    try: o, e = p.communicate(timeout=sec); return p.returncode, e
    except subprocess.TimeoutExpired: p.kill(); p.communicate(); return "stuck", ""
def run(cmd, **kw): p = start(cmd, **kw); rc, e = done(p); p.err = e; p.rc = rc; return p
ISO = ["scripts/cargo-iso"]
if OLD == ["own-list"]:  # a build inside a build in its own process list; nothing is mounted over /proc here
    p = start(["cargo", "check"], NEST="sleep 1; unshare -Urpf --mount-proc env cargo check"); until(lambda: there(p, "run")); held = []
    for i in (0, 1):
        f = open(f"{SLOTS}/global-{i}.lock", "a") if os.path.exists(f"{SLOTS}/global-{i}.lock") else open(os.open(f"{SLOTS}/global-{i}.lock", os.O_RDWR | os.O_CREAT, 0o600), "r+")
        try: fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB); held.append(f)
        except BlockingIOError: pass
    ok("the other slot is taken", len(held), 1); rc = done(p)[0]
    ok("a build inside a build in its own process list does not wait, with both slots taken", (rc, open(f"/tmp/log/{p.call}.nestrc").read().strip() if there(p, "nestrc") else None), (0, "0"))
    sys.exit(failed > 0)
# --- the folder under the real umask 002, whoever starts first (2026-11-30: cargo-iso, told to use the
# launcher's folder, made it group-writable first and the launcher rightly refused every build)
os.umask(0o002)
def private(): s = os.stat(SLOTS); return (s.st_uid, s.st_mode & 0o777)
def fresh_lock():
    for d in (SLOTS, OLDDIR): shutil.rmtree(d, ignore_errors=True)  # inside the sandbox's own /run/lock only
for iso_env in ({}, {"EMUWIZ_CARGO_SLOT_DIR": OLDDIR}):  # unset, or a session that inherited the first install's setting
    why = "inherited setting" if iso_env else "no setting"
    for order in ("cargo-iso first", "launcher first"):
        fresh_lock(); steps = [ISO + ["check"], ["cargo", "check"]]
        if order == "launcher first": steps.reverse()
        for i, cmd in enumerate(steps):
            p = run(cmd, home="/tmp/homeU", **iso_env); ok(f"umask 002, {why}, {order}: build {i + 1}", (p.rc, there(p, "run")), (0, True))
            ok(f"umask 002, {why}, {order}: the folder is private after {i + 1}", private(), (os.getuid(), 0o700))
    if iso_env: ok("cargo-iso did make its own folder group-writable", os.stat(OLDDIR).st_mode & 0o777, 0o775)
fresh_lock(); both = [start(ISO + ["check"], home="/tmp/homeU"), start(["cargo", "check"], home="/tmp/homeV")]
ok("umask 002, both at once on an empty /run/lock (as after a restart)", [done(p)[0] for p in both], [0, 0]); ok("and the folder is private", private(), (os.getuid(), 0o700))
os.chmod(SLOTS, 0o775); p = run(ISO + ["check"], home="/tmp/homeU"); ok("a group-writable folder is still refused through cargo-iso", (p.rc, there(p, "run")), (75, False)); ok("and not changed to fit", os.stat(SLOTS).st_mode & 0o777, 0o775); fresh_lock()
# --- jobs, in every checkout
for w in [TOP, *OLD]:
    n = os.path.basename(w)
    ok(f"{n}: no setting", out(run(ISO + ["check"], cwd=w).call, "jobs"), str(MOST))
    ok(f"{n}: 24 is lowered", out(run(ISO + ["check"], cwd=w, CARGO_BUILD_JOBS="24").call, "jobs"), str(MOST))
    ok(f"{n}: 3 is kept", out(run(ISO + ["check"], cwd=w, CARGO_BUILD_JOBS="3").call, "jobs"), "3")
    ok(f"{n}: -j 24 is lowered, the test's own is not", out(run(ISO + ["test", "-j", "24", "--", "-j", "24"], cwd=w).call, "args"), f"test -j {MOST} -- -j 24")
    ok(f"{n}: exit status", run(ISO + ["check"], cwd=w, EXIT="7").rc, 7)
    p = run(ISO + ["check"], cwd=w, NEST="scripts/cargo-iso check -j 24", CARGO_BUILD_JOBS="24")
    ok(f"{n}: a nested cargo-iso", (p.rc, out(p.call + ".nested", "jobs"), out(p.call + ".nested", "args")), (0, str(MOST), f"check -j {MOST}"))
for j in ("0", "-1", "default", "9x", "008", "9" * 20): ok(f"CARGO_BUILD_JOBS={j}", out(run(["cargo", "check"], CARGO_BUILD_JOBS=j).call, "jobs"), str(MOST))
ok("quiet when nothing is lowered", run(["cargo", "check"]).err, "")
ok("says what it lowered", "at most" in run(["cargo", "check"], CARGO_BUILD_JOBS="20").err)
for a, want in (("build -j24", f"build -j{MOST}"), ("build -j=24", f"build -j{MOST}"), ("build --jobs 24", f"build --jobs {MOST}"), ("build --jobs=24", f"build --jobs={MOST}"),
                ("build -vj24", f"build -vj{MOST}"), ("build -j default", f"build -j {MOST}"), ("build -j 2", "build -j 2"), ("build --config build.jobs=24", f"build -j {MOST} --config build.jobs=24"),
                ("+stable --config=build.jobs=24 test --lib", f"+stable --config=build.jobs=24 test -j {MOST} --lib"), ("build --config x=1 -j 2", "build --config x=1 -j 2"),
                ("test -p jobs -pj24 -F j24", "test -p jobs -pj24 -F j24"), ("run x -j 24", "run x -j 24"), ("metadata --config a=1", "metadata --config a=1")):
    ok(a, out(run(["cargo", *a.split()]).call, "args"), want)
ok("a make's job server is not used", out(run(["cargo", "check"], MAKEFLAGS="-j24", CARGO_MAKEFLAGS="-j24").call, "make"), "")
p = run(["cargo", "check"], NEST="CARGO_MAKEFLAGS=-j8 cargo check"); ok("an outer build's job server is", out(p.call + ".nested", "make"), "-j8")
# --- one queue: different HOMEs, sessions, checkouts, and everything that could move or lift it
old = (OLD + [TOP])[0]
a = start(ISO + ["check"], cwd=old, home="/tmp/homeA", HOLD="1"); b = start(ISO + ["check"], cwd=TOP, home="/tmp/homeB", HOLD="1", EMUWIZ_CARGO_SLOT_DIR="/tmp/elsewhere")
ok("two builds from two homes run", until(lambda: there(a, "run") and there(b, "run")))
more = [start(ISO + ["check"], cwd=TOP, home="/tmp/homeC", HOLD="1"), start(ISO + ["test"], cwd=old, home="/tmp/homeD", HOLD="1", EMUWIZ_CARGO_MAX_BUILDS="0"),
        start(ISO + ["check"], cwd=TOP, home="/tmp/homeE", HOLD="1", EMUWIZ_CARGO_SLOT="0", EMUWIZ_CARGO_GLOBAL="0 " + "0" * 32), start(["cargo", "clippy"], home="/tmp/homeF", HOLD="1"),
        start(ISO + ["--rust-analyzer", "check"], cwd=TOP, home="/tmp/homeG", HOLD="1"),
        start(["env", "-i", "PATH=/tmp/first:/tmp/real:/usr/bin:/bin", "HOME=/tmp/homeH", "CALL=bare", "HOLD=1", "cargo", "build"], home="/tmp/homeH")]
more[-1].call = "bare"
time.sleep(2.5)
ok("six more, however started, all wait", [there(p, "run") for p in more], [False] * 6)
ok("exactly the two slots are locked", sorted(x for x in os.listdir(SLOTS) if x.startswith("global")), ["global-0.lock", "global-1.lock"])
light = run(["cargo", "metadata"]); ok("a command that builds nothing does not wait", light.rc, 0)
other = run(["cargo", "build", "-j", "24"], cwd="/tmp/other", CARGO_BUILD_JOBS="24"); ok("another project does not wait and is untouched", (other.rc, out(other.call, "jobs"), out(other.call, "args")), (0, "24", "build -j 24"))
go(a); ok("a finished build ends with its status", done(a)[0], 0)
ok("one waiting build starts, and only one", until(lambda: sum(there(p, "run") for p in more) == 1) and (time.sleep(1.2) or sum(there(p, "run") for p in more)), 1)
most_at_once = 0
def running(): return sum(there(p, "run") and not there(p, "end") for p in [b, *more])
go(b); done(b)
end = time.time() + 40
while time.time() < end and not all(there(p, "end") for p in more):
    most_at_once = max(most_at_once, running())
    for p in more:
        if there(p, "run") and not there(p, "go"): time.sleep(0.4); most_at_once = max(most_at_once, running()); go(p)
    time.sleep(0.05)
ok("all six finish", [done(p)[0] for p in more], [0] * 6); ok("never more than two at once", most_at_once, 2)
# --- release and failures
def free():
    n = 0
    for i in (0, 1):
        with open(f"{SLOTS}/global-{i}.lock") as f:
            try: fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB); n += 1
            except BlockingIOError: pass
    return n
ok("both slots are free at the end", free(), 2)
a = start(["cargo", "check"], HOLD="1"); until(lambda: there(a, "run")); ok("a build holds one slot", free(), 1)
os.kill(a.pid, signal.SIGTERM); rc = done(a)[0]; ok("TERM reaches cargo, whose status is returned", (open(f"/tmp/log/{a.call}.sig").read().strip(), rc), ("TERM", 143)); ok("and the slot is free", free(), 2)
a = start(["cargo", "check"], HOLD="1"); until(lambda: there(a, "run")); os.kill(a.pid, signal.SIGINT); ok("INT too", (done(a)[0], free()), (130, 2))
a = start(["cargo", "check"], HOLD="1"); until(lambda: there(a, "run")); os.killpg(a.pid, signal.SIGINT); ok("Ctrl-C (the whole group) too", (done(a)[0], free()), (130, 2))
a = start(["cargo", "check"], HOLD="1"); until(lambda: there(a, "run")); cp = int(open(f"/tmp/log/{a.call}.pid").read()); os.kill(a.pid, signal.SIGKILL); a.wait()
def alive(pid):
    try: return open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError: return False
ok("killed outright: cargo ends and the slot is free", until(lambda: not alive(cp)) and free(), 2)
a = start(["cargo", "check"], HOLD="1"); until(lambda: there(a, "run")); cp = int(open(f"/tmp/log/{a.call}.pid").read()); os.kill(cp, signal.SIGKILL); ok("cargo killed: the same signal is reported, slot free", (done(a)[0], free()), (-9, 2))
a = start(["cargo", "check"], HOLD="1"); b = start(["cargo", "check"], HOLD="1"); until(lambda: there(a, "run") and there(b, "run")); c = start(["cargo", "check"]); time.sleep(0.8)
os.kill(c.pid, signal.SIGINT); rc = done(c)[0]; ok("a waiting build can be interrupted and starts nothing", (rc != 0, there(c, "run")), (True, False))
c = start(["cargo", "check"]); time.sleep(0.8); os.kill(a.pid, signal.SIGKILL); a.wait(); ok("a waiting build starts after a holder is killed", done(c)[0], 0); go(b); done(b)
p = run(["cargo", "check"], DAEMON="1"); ok("a daemon left behind keeps no slot", (p.rc, free()), (0, 2))
a = start(["cargo", "check"], HOLD="1"); until(lambda: there(a, "run"))
for name, nest in (("a build inside a build", "cargo check"), ("with an empty environment", "env -i PATH=$PATH HOME=/tmp/x CALL=$CALL cargo check"), ("with another HOME", "HOME=/tmp/y scripts/cargo-iso check")):
    p = run(["cargo", "check"], NEST=nest); ok(f"{name} does not wait, with both slots taken", (p.rc, open(f"/tmp/log/{p.call}.nestrc").read().strip() if there(p, "nestrc") else None), (0, "0"))
go(a); done(a)
# --- memory: which two builds run together
os.makedirs("/tmp/t/deps"); shutil.copy("/usr/bin/sleep", "/tmp/t/deps/archivefs_core-1"); os.symlink("/usr/bin/python3", "/tmp/real/rustc")
def mem(gib):
    with open("/tmp/meminfo", "w") as f: f.write(f"MemTotal: 1 kB\nMemAvailable: {int(gib * 2**20)} kB\n" if gib is not None else "nothing\n")
K = ["cargo", "check", "--workspace", "--all-targets"]; Y = ["cargo", "clippy", "--workspace", "--all-targets"]; I = ["cargo", "test", "-p", "archivefs-cli"]
C = ["cargo", "test", "-p", "archivefs-core", "--lib"]; G = ["cargo", "test", "-p", "archivefs-gui", "--lib"]; X = ["cargo", "clippy"]
LOW = {"CARGO_PROFILE_TEST_DEBUG": "0", "CARGO_PROFILE_DEV_DEBUG": "0"}
def pair(name, first, role, second, gib, want, alloc="0", after=None, **kw):
    mem(200); a = start(first, HOLD="1", ROLE=role, ALLOC=alloc, **LOW); until(lambda: there(a, "up" if role else "run"))
    mem(gib); b = start(second, HOLD="1", **{**LOW, **kw}); time.sleep(2.2 if not want else 0.2)
    got = until(lambda: there(b, "run"), 4) if want else there(b, "run"); ok(f"{name}, {gib} GiB free: {'start' if want else 'wait'}", got, want)
    if after: after(a, b)
    go(a); done(a); ok(f"{name}: the second runs once the first has ended", until(lambda: there(b, "run"), 5)); go(b); ok(f"{name}: both slots free", (done(b)[0], free()), (0, 2))
for name, cmd in (("core", C), ("GUI", G), ("unmeasured", X)):
    for gib in (0.3, None):
        mem(gib); t0 = time.time(); p = run(cmd, **LOW); ok(f"alone, {name}, {gib} GiB free: starts at once", (p.rc, there(p, "run"), time.time() - t0 < 2, "memory" in p.err), (0, True, True, False))
for gib, want in ((26.8, True), (22.5, True), (22.3, False)): pair("GUI beside GUI just begun", G, "compile", G, gib, want)
for gib, want in ((23.6, False), (26.8, False), (32.9, False), (190, False)): pair("core beside core just begun", C, "compile", C, gib, want)
for a1, b1 in ((C, X), (X, C)): pair("core and unmeasured, plenty free", a1, None, b1, 190, False)
for nm, cmd, need in (("check", K, 9.0), ("clippy", Y, 9.1), ("CLI", I, 7.7)):
    for d, want in ((0.2, True), (-0.2, False)):
        pair(f"{nm} beside GUI", G, "compile", cmd, round(7.7 + need + 7 + d, 1), want); pair(f"GUI beside {nm}", cmd, "compile", G, round(7.7 + need + 7 + d, 1), want)
        pair(f"{nm} beside core", C, "compile", cmd, round(12.9 + need + 7 + d, 1), want); pair(f"{nm} beside core tests", C, "tests", cmd, round(5.3 + need + 7 + d, 1), want)
        pair(f"{nm} beside itself", cmd, "compile", cmd, round(2 * need + 7 + d, 1), want)
pair("GUI beside CLI tests", I, "tests", G, 15.5, True); pair("GUI beside CLI tests", I, "tests", G, 15.1, False)
pair("a check has no test phase", K, "tests", G, 22.0, False); pair("the ratchet's clippy", G, "compile", [*Y, "--locked", "--message-format=json"], 24.1, True)
for cmd in (K[:2], K[:3], K + ["-p", "archivefs-core"], K + ["--release"], K + ["--features", "x"], Y[:2], ["cargo", "clippy", "-p", "archivefs-gui"], I + ["--lib"], I + ["--release"], I + ["-p", "archivefs-core"]):
    pair(f"unmeasured: {' '.join(cmd[1:])}", G, "compile", cmd, 30.0, False)
pair("check with full debug info is unmeasured", G, "compile", K, 30.0, False, CARGO_PROFILE_DEV_DEBUG="2")
for gib, want in ((26.8, False), (27.7, True)): pair("core beside GUI just begun", G, "compile", C, gib, want); pair("GUI beside core just begun", C, "compile", G, gib, want)
for gib, want in ((22.3, False), (25.3, True)): pair("core beside tests", C, "tests", C, gib, want)
for gib, want in ((20.1, True), (19.9, False)): pair("GUI beside tests", C, "tests", G, gib, want)
for gib, want in ((20.1, True), (19.9, False)): pair("GUI beside GUI tests", G, "tests", G, gib, want)
pair("what the first already uses is not counted twice", G, "compile", G, 21.5, True, alloc="1200")
for gib, want in ((46.0, False), (48.0, False), (48.4, True)): pair("unmeasured beside unmeasured", X, None, X, gib, want)
pair("unmeasured beside core", C, "compile", X, 30.0, False); pair("core beside unmeasured", X, None, C, 30.0, False)
pair("GUI with full debug info is unmeasured", G, "compile", G, 26.8, False, CARGO_PROFILE_TEST_DEBUG="2")
for cmd in (G + ["--release"], G[:-1], G + ["--features", "x"], ["cargo", "test", "--workspace"], ["cargo", "test", "--lib"], ["cargo", "test", "--config", "a=1", *G[2:]], ["cargo", "+nightly", *G[1:]]):
    pair(f"unmeasured: {' '.join(cmd[1:])}", G, "compile", cmd, 26.8, False)
pair("with RUSTFLAGS it is unmeasured", G, "compile", G, 26.8, False, RUSTFLAGS="-g")
pair("memory unreadable", G, "compile", G, None, False)
pair("tests that are unmeasured", X, "tests", G, 26.8, False)
def more_free(a, b): mem(40); ok("a waiting build starts when memory frees", until(lambda: there(b, "run"), 5))
pair("GUI beside core, then memory frees", C, "compile", G, 26.8, False, after=more_free)
# The record of the running build cannot be used: the second waits.
for name, spoiled in (("garbage", b"{"), ("another build's", b'{"who": "1:1", "state": "runs", "class": "gui"}'), ("empty", b"")):
    mem(200); a = start(G, HOLD="1", **LOW); until(lambda: there(a, "run")); n = next(i for i in (0, 1) if open(f"{SLOTS}/global-{i}.lock").read().startswith(str(a.pid) + ":"))
    with open(f"{SLOTS}/build-{n}.json", "wb") as f: f.write(spoiled)
    b = start(G, HOLD="1", **LOW); time.sleep(2); ok(f"a record that is {name}: the second waits", there(b, "run"), False); go(a); done(a); ok("and then runs", until(lambda: there(b, "run"), 5)); go(b); done(b)
# A first build that was killed outright leaves no memory claim.
mem(200); a = start(C, HOLD="1", **LOW); until(lambda: there(a, "run")); os.kill(a.pid, signal.SIGKILL); a.wait(); until(lambda: free() == 2)
mem(1); t0 = time.time(); p = run(C, **LOW); ok("after a kill the next build is alone and starts at once", (p.rc, time.time() - t0 < 2), (0, True))
# First come, first served among those waiting for memory; a stopped one does not block the other.
mem(200); a = start(C, HOLD="1", **LOW); until(lambda: there(a, "run")); mem(10); b = start(C, HOLD="1", **LOW); time.sleep(1.2); os.kill(b.pid, signal.SIGSTOP); go(a); done(a)
c = start(G, HOLD="1", **LOW); ok("a stopped waiting build does not block the next for long", until(lambda: there(c, "run"), 9)); os.kill(b.pid, signal.SIGCONT); time.sleep(1.5); ok("continued, it waits its turn", there(b, "run"), False); go(c); done(c); ok("then runs", until(lambda: there(b, "run"), 5)); go(b); done(b)
mem(200); a = start(C, HOLD="1", **LOW); until(lambda: there(a, "run")); mem(10); b = start(C, HOLD="1", **LOW); time.sleep(1.2); c = start(G, HOLD="1", **LOW); time.sleep(0.6); go(a); done(a)
ok("the one that waited longer goes first", until(lambda: there(b, "run"), 5) and not there(c, "run")); go(b); done(b); ok("and then the other", until(lambda: there(c, "run"), 5)); go(c); done(c)
mem(200); a = start(C, HOLD="1", **LOW); until(lambda: there(a, "run")); mem(10); b = start(C, **LOW); time.sleep(1.2); os.kill(b.pid, signal.SIGINT); rc = done(b)[0]; ok("a build waiting for memory can be interrupted", (rc != 0, there(b, "run"), free()), (True, False, 1)); go(a); done(a)
mem(200); a = start(C, HOLD="1", **LOW); until(lambda: there(a, "run")); mem(1); p = run(["cargo", "metadata"]); ok("a command that builds nothing ignores memory", p.rc, 0); go(a); done(a)
mem(200); p = run(C, NEST="cargo check", **LOW); ok("a build inside a build ignores memory", p.rc, 0)
mem(200)
# --- cargo-iso's own queue pointed at the same folder: no waiting for itself, still two
same = {"EMUWIZ_CARGO_SLOT_DIR": SLOTS}
a, b = (start(ISO + ["check"], home=f"/tmp/homeS{i}", HOLD="1", **same) for i in (1, 2))
ok("the same folder for cargo-iso's own queue: two run", until(lambda: there(a, "run") and there(b, "run")))
c, d = start(ISO + ["check"], cwd=old, home="/tmp/homeS3", HOLD="1", **same), start(ISO + ["check"], home="/tmp/homeS4", HOLD="1"); time.sleep(1.5)
ok("and two more wait", [there(c, "run"), there(d, "run")], [False, False]); go(a, b, c, d); ok("all four finish", [done(p)[0] for p in (a, b, c, d)], [0] * 4)
p = run(ISO + ["check"], NEST="scripts/cargo-iso check", **same); ok("and a nested one does not wait", (p.rc, open(f"/tmp/log/{p.call}.nestrc").read().strip()), (0, "0"))
# --- a folder that cannot be trusted refuses, never builds outside the queue
def refused(name):
    p = run(["cargo", "check"]); ok(name, (p.rc, there(p, "run")), (75, False))
os.rename(SLOTS, SLOTS + ".kept"); os.symlink("/tmp/other", SLOTS); refused("a link for the folder is refused"); os.unlink(SLOTS)
open(SLOTS, "w").close(); refused("a file for the folder is refused"); os.unlink(SLOTS)
os.mkdir(SLOTS); os.chmod(SLOTS, 0o777); refused("a folder others can write is refused"); os.chmod(SLOTS, 0o700)
os.symlink("/tmp/other/x", SLOTS + "/global-0.lock"); refused("a link for a slot is refused"); os.unlink(SLOTS + "/global-0.lock")
os.mkfifo(SLOTS + "/global-0.lock"); refused("a pipe for a slot is refused, not waited for"); os.unlink(SLOTS + "/global-0.lock")
os.mkdir(SLOTS + "/global-0.lock"); refused("a folder for a slot is refused"); os.rmdir(SLOTS + "/global-0.lock")
os.chmod(SLOTS, 0o500); refused("a folder it cannot write is refused"); os.chmod(SLOTS, 0o700)
ok("and builds again once it is sound", run(["cargo", "check"]).rc, 0)
ok("no cargo behind it", run(["cargo", "check"], PATH="/tmp/first:/usr/bin:/bin").rc, 127)
print(f"\nemuwiz-cargo-jobs tests: {passed} passed, {failed} failed"); sys.exit(failed != 0)
