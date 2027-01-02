#!/usr/bin/env python3
"""JSON bridge between EmuWiz Blue and the ROSETTA backend. One command per call, one JSON object on stdout.
Blue (a separate process) calls this; research itself runs in its own detached worker (rosetta_job.py), so it can never freeze the GUI.
Secrets: an API key is only ever read from stdin (never argv, never stdout, never logged).

  rosetta_bridge.py providers                       -> {"profiles": [{name, base_url, model, ..., "has_key": bool}]}
  rosetta_bridge.py provider-save                   stdin: {"profile": {...}, "api_key": null|""|"text"}
  rosetta_bridge.py provider-delete NAME
  rosetta_bridge.py models|test|capabilities        stdin: {"profile": {...}, "api_key": optional}   (unsaved form values are fine)
  rosetta_bridge.py version                         -> {"bridge_version": N}; Blue refuses to start research when N is below what it needs
  rosetta_bridge.py systems                         -> which systems have research tools (others: supported=false + reason)
  rosetta_bridge.py job-start                       stdin: job JSON (see rosetta_job.py) -> {"job_id": ...}; starts nothing unless called
  rosetta_bridge.py job-status [JOB_ID]             -> state, progress, new log lines since "--from N"
  rosetta_bridge.py job-pause|job-resume|job-stop
  rosetta_bridge.py finding-confirm                 stdin: {"job_key", "finding_id", "confirmed": true|false} -> {"confirmed_by_owner": date|null}; the
                                                    person's own word, kept beside a finding; it never changes a proof
  rosetta_bridge.py compare                         -> every finished run per model (verified, seconds, tokens)
"""
import json, os, subprocess, sys, time, fcntl
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
import rosetta_providers as P
import rosetta_systems as RS
import rosetta_record as JR
BRIDGE_VERSION = 8   # 8: a job with mode switch_check tests one existing code without a model (rosetta_switch_job.py). 7: finding-confirm; a job with mode value_search finds a value the game counts with, without a model; a finding is 'proven_in_emulator' until all four requirements for 'verified' are met (rosetta_value_job.py, rosetta_scan.py); an older helper would start a model for it. 6: a value that merely holds is never called verified (rosetta_verify.py); an older helper could say so wrongly. 5: a job holds a lease from Big Brain's resource controller while it uses Big Brain's model (rosetta_lease.py). 4: a job may carry an `objective` (rosetta_job.py adds its `instruction` to the model's first message); an older helper would silently ignore it. 3: the supported-systems list comes from rosetta_systems.py (SNES added); raise it whenever that table or a command changes. 2: `job-status --from N` no longer reads N as a job id (the live activity panel was always empty with 1)
ROOT = os.path.dirname(HERE); DIR = ROOT + '/research'; JOBS = DIR + '/centre/jobs'
STOP, PAUSE, LOCK = DIR + '/STOP', DIR + '/PAUSE', DIR + '/lock'
SYSTEMS = RS.supported()   # one table (rosetta_systems.py): adding a platform is a table entry, a disassembler and an emulator wrapper

def out(o): print(json.dumps(o)); sys.exit(0)
def fail(msg): print(json.dumps({'error': msg})); sys.exit(1)
def read_in():
    try: return json.load(sys.stdin)
    except Exception: fail('expected JSON on stdin')
def running():
    if not os.path.exists(LOCK): return False
    with open(LOCK) as f:
        try: fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB); return False
        except OSError: return True
def flag(path, on):
    if on: open(path, 'w').close()
    elif os.path.exists(path): os.remove(path)
def form_profile(d):
    p = {**P.DEFAULTS, **d['profile']}; p['name'] = p.get('name', '').strip() or '_unsaved'
    if d.get('api_key'): p['_key'] = d['api_key']
    return p

def main(a):
    cmd = a[0] if a else ''
    if cmd == 'version': out({'bridge_version': BRIDGE_VERSION, 'engine_version': JR.ENGINE_VERSION})
    if cmd == 'providers':
        out({'profiles': [{**P.get(n), 'has_key': P.has_key(n)} for n in sorted(P.profiles())]})
    if cmd == 'provider-save':
        d = read_in()
        try: P.save(d['profile'], d.get('api_key'))
        except Exception as e: fail(str(e))
        out({'ok': True})
    if cmd == 'provider-delete': P.delete(a[1]); out({'ok': True})
    if cmd in ('models', 'test', 'capabilities'):
        p = form_profile(read_in())
        try:
            if cmd == 'models': out({'models': P.models(p)})
            if cmd == 'test': ok, text = P.test(p); out({'ok': ok, 'text': text})
            caps = P.capabilities(p)
            out({'capabilities': {k: {'ok': v[0], 'note': v[1]} for k, v in caps.items()}})
        except Exception as e: fail(P.redact(f'{type(e).__name__}: {e}', p))
    if cmd == 'systems': out({'systems': {k: {'supported': v[0], 'reason': v[1]} for k, v in SYSTEMS.items()}})
    if cmd == 'job-start':
        if running(): fail('research is already running')
        job = read_in()
        if not SYSTEMS.get(job.get('system'), (False,))[0]: fail(f"{job.get('system')}: not supported yet")
        jid = time.strftime('%Y%m%dT%H%M%S'); d = f'{JOBS}/{jid}'; os.makedirs(d)
        json.dump(job, open(d + '/job.json', 'w')); flag(STOP, False); flag(PAUSE, False)   # Start was an explicit user action in Blue
        log = open(d + '/log.txt', 'w')
        worker = {'value_search': '/rosetta_value_job.py', 'switch_check': '/rosetta_switch_job.py'}.get(job.get('mode'), '/rosetta_job.py')   # the first two: no model
        pr = subprocess.Popen([sys.executable, '-u', HERE + worker, d + '/job.json'], stdout=log, stderr=subprocess.STDOUT,
                              stdin=subprocess.DEVNULL, start_new_session=True)
        open(d + '/pid', 'w').write(str(pr.pid)); open(JOBS + '/latest', 'w').write(jid)
        out({'job_id': jid, 'pid': pr.pid})
    if cmd in ('job-status', 'job-pause', 'job-resume', 'job-stop'):
        if cmd == 'job-pause': flag(PAUSE, True); out({'ok': True})
        if cmd == 'job-resume': flag(PAUSE, False); out({'ok': True})
        if cmd == 'job-stop': flag(STOP, True); out({'ok': True})
        # the value after --from is not a job id
        jid = next((x for i, x in enumerate(a[1:], 1) if not x.startswith('--') and a[i - 1] != '--from'), None) or (open(JOBS + '/latest').read().strip() if os.path.exists(JOBS + '/latest') else None)
        if not jid: out({'state': 'idle'})
        start = int(a[a.index('--from') + 1]) if '--from' in a else 0
        lines = open(f'{JOBS}/{jid}/log.txt', errors='replace').read().splitlines() if os.path.exists(f'{JOBS}/{jid}/log.txt') else []
        events = [json.loads(l[6:]) for l in lines if l.startswith('EVENT ')]
        state = 'paused' if os.path.exists(PAUSE) and running() else 'running' if running() else 'finished'
        prog = next(({'i': e['i'], 'total': e['total'], 'game': e['game'], 'profile': e['profile']} for e in reversed(events) if e['ev'] == 'item'), None)
        out({'job_id': jid, 'state': state, 'progress': prog, 'next_line': len(lines),
             'lines': [l for l in lines[start:] if not l.startswith('EVENT ')], 'results': [e for e in events if e['ev'] == 'result'],
             'errors': [e for e in events if e['ev'] == 'error']})
    if cmd == 'finding-confirm':
        d = read_in(); os.makedirs(DIR, exist_ok=True)
        with open(LOCK, 'a') as lock:   # a running job rewrites its record: the two must never write at the same time
            try: fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError: fail('research is running; confirm this when it has finished')
            try: when = JR.confirm(DIR, str(d.get('job_key')), str(d.get('finding_id')), d.get('confirmed') is True)
            except (OSError, ValueError) as e: fail(e.strerror or 'the record cannot be read' if isinstance(e, OSError) else str(e))
        out({'confirmed_by_owner': when})
    if cmd == 'compare':
        rows = []
        if os.path.exists(DIR + '/done.jsonl'):
            for l in open(DIR + '/done.jsonl'):
                r = json.loads(l)
                if r['job'].startswith('centre:') and r.get('model'): rows.append({**r, 'profile': r['job'].split(':')[1], 'mode': r['job'].split(':')[2]})
        out({'runs': rows})
    fail('unknown command; see the module docstring')

if __name__ == '__main__': main(sys.argv[1:])
