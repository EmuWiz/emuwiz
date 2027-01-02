#!/usr/bin/env python3
"""Big Brain's model for one research job, asked for through the one resource controller (`bb-controller`).
A job that talks to Big Brain's own address holds a lease while it runs: the controller starts the model when resources allow, keeps it
on while the lease is renewed, and is free to stop it when the lease is released or runs out. A job never starts, stops or switches the
model itself, and never reads the controller's key. Any other provider (another server, the laptop, a paid service) is left alone.
Nothing here reads GPU figures: whether a game is running and why the model is not available come from the controller's own answer."""
import json, os, subprocess, threading, time, urllib.parse

def controller(): return os.environ.get('BB_CONTROLLER') or os.path.expanduser('~/bin/bb-controller')

def _run(args, timeout):
    """(exit code, output lines); (None, []) when there is no controller on this computer or it does not answer in time."""
    try: r = subprocess.run([controller(), *args], capture_output=True, text=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired): return None, []
    return r.returncode, [l for l in r.stdout.splitlines() if l.strip()]

def _json(lines):
    for l in reversed(lines):
        try:
            d = json.loads(l)
            if isinstance(d, dict): return d
        except ValueError: pass
    return None

def info():
    """The controller's read-only answer for programs (state, reason, gaming, waiting_for_resources, base_url), or None."""
    rc, lines = _run(['info'], 20)
    return _json(lines) if rc == 0 else None

def _place(url):
    u = urllib.parse.urlsplit(str(url or ''))
    return (u.hostname or '').lower(), u.port

def is_big_brain(base_url, answer=None):
    """Whether this provider address is the model the controller looks after (same host and port)."""
    answer = answer if answer is not None else info()
    return bool(answer and answer.get('base_url') and _place(base_url)[1] and _place(base_url) == _place(answer['base_url']))

def why_not(answer):
    """One plain sentence for the page: why the model is not there now."""
    if not answer: return 'Big Brain\'s resource controller is not running on this computer.'
    if answer.get('gaming'): return 'A game is running (' + str(answer.get('gaming_reason') or 'the graphics card is in use') + '). Research waits and goes on afterwards.'
    if answer.get('state') == 'starting': return 'The model is loading.'
    return 'Waiting for Big Brain: ' + str(answer.get('reason') or answer.get('state') or 'not available') + '.'

_seen = [0.0, ('go', '', 0)]
def decision(every=10):
    """('go' | 'pause', reason, 0) for a job that holds a lease: the controller's own answer to "is a game running?", asked at most
    every `every` seconds. It replaces the research engine's own reading of the graphics card while the model is Big Brain's: that
    reading counts Big Brain's model as a game and pauses the job whenever the model is busy answering it. One place decides."""
    if time.time() - _seen[0] >= every:
        a = info()
        _seen[:] = [time.time(), ('pause', why_not(a), 0) if a and a.get('gaming') else ('go', '', 0)]
    return _seen[1]

class Lease:
    """with Lease(name, minutes) as lease: lease.wait(...) ; the model stays on until the block ends, however it ends."""
    def __init__(self, name, minutes, every=120):
        self.name, self.minutes, self.every = name, max(5, min(int(minutes), 360)), every
        self.held, self._stop, self._thread = False, threading.Event(), None

    def wait(self, seconds, stopped=lambda: False, say=lambda answer: None, step=30):
        """Asks for the model and waits up to `seconds` for it to answer. Returns (True, base_url) or (False, reason).
        `stopped()` true ends the wait; `say(answer)` is called with the controller's answer while waiting."""
        end = time.time() + seconds
        while True:
            left = max(1, int(min(step, end - time.time())))
            rc, lines = _run(['request', self.name, str(self.minutes), '--wait', str(left), '--json'], left + 30)
            if rc is None or rc == 3: return False, why_not(None)
            self.held = True
            if rc == 0:
                self._thread = threading.Thread(target=self._keep, daemon=True); self._thread.start()
                return True, (_json(lines) or {}).get('base_url')
            answer = info(); say(answer)
            if stopped(): self.release(); return False, 'stopped'
            if time.time() >= end: self.release(); return False, why_not(answer)

    def again(self, seconds):
        """Asks once more for the model after it stopped answering. True when it answers again."""
        left = max(1, int(seconds))
        return _run(['request', self.name, str(self.minutes), '--wait', str(left), '--json'], left + 30)[0] == 0

    def _keep(self):
        while not self._stop.wait(self.every): _run(['renew', self.name, str(self.minutes)], 20)

    def release(self):
        self._stop.set()
        if self.held: _run(['release', self.name], 20); self.held = False

    def __enter__(self): return self
    def __exit__(self, *exc): self.release(); return False
