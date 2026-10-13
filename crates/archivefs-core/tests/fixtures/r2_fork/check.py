"""Reviewer fork reproducers, with preservation assertions. Synthetic TMPDIR only.
Usage: python3 check.py DRIVER GATE_SO fresh|continue|death
Build the driver against the candidate rlib with --export-dynamic; see README.md.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

DRIVER, GATE, mode = sys.argv[1:]
base = Path(tempfile.mkdtemp(prefix="r2-fork-", dir=os.environ["TMPDIR"]))
ready, release = base / "ready", base / "release"
prefix = "R2_DEATH" if mode == "death" else "R2_FORK"
env = dict(os.environ, LD_PRELOAD=str(Path(GATE).resolve()))
env.update({prefix + "_ROOT": str(base / "roms"),
            prefix + "_READY": str(ready), prefix + "_RELEASE": str(release),
            "R2_FORK_BASE": str(base)})
log_path = base / "parent.log"

def undo():
    return subprocess.run([DRIVER, "undo", str(base)], capture_output=True,
                          text=True, timeout=15)

with log_path.open("w") as log:
    parent = subprocess.Popen([DRIVER, "apply", str(base)], env=env,
                              stdout=log, stderr=log)
    try:
        for _ in range(1500):
            if ready.exists():
                break
            if parent.poll() is not None:
                raise AssertionError(log_path.read_text())
            time.sleep(.005)
        assert ready.exists(), "fork boundary never reached"
        if mode == "death":
            parent.kill()
            parent.wait(timeout=10)
        held = undo()
        (base / "held-undo.log").write_text(held.stdout + held.stderr)
        assert held.returncode != 0 and "active in another process" in held.stderr
        journal = next((base / "journals").glob("*.json"))
        pending = json.loads(journal.read_text())
        assert pending["state"] == "applying", pending
        assert pending["entries"][0]["state"] == "applying", pending
        if mode == "fresh":
            text = log_path.read_text()
            assert "FORK_FRESH_UNDO_RESULT ok=false" in text, text
            assert (base / "roms/item0.original.hdf").read_bytes() == b"bytes of item0"
        if mode == "continue":
            # The child returned through Rust destruction after its checkpoint
            # refusal. The independent Undo above proves that did not unlock
            # the live parent's flock.
            assert "inherited transaction authority refused" in log_path.read_text()
        release.write_text("release")
        parent.wait(timeout=20)
        if mode == "fresh":
            assert parent.returncode == 0, log_path.read_text()
            applied = json.loads(journal.read_text())
            assert applied["state"] == "applied"
            assert applied["entries"][0]["state"] == "applied"
        if mode == "continue":
            assert parent.returncode != 0, "ambiguous Apply must not report success"
            ambiguous = json.loads(journal.read_text())
            assert ambiguous["entries"][0]["state"] == "applying", ambiguous
        for _ in range(100):
            restored = undo()
            if restored.returncode == 0:
                break
            time.sleep(.01)
        (base / "final-undo.log").write_text(restored.stdout + restored.stderr)
        assert restored.returncode == 0, restored.stdout + restored.stderr
        assert (base / "roms/item0.original.hdf").read_bytes() == b"bytes of item0"
        assert not (base / "roms/item0 canonical.hdf").exists()
        final = json.loads(journal.read_text())
        assert final["state"] == "rolled_back"
        assert final["entries"][0]["state"] == ("skipped" if mode == "death" else "rolled_back")
        print(json.dumps(dict(mode=mode, fixture=str(base), parent_returncode=parent.returncode,
                              held_undo_refused=True, final_undo_verified=True)))
    finally:
        release.write_text("release")
        if parent.poll() is None:
            parent.kill()
            parent.wait(timeout=10)
