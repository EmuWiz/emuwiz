#!/usr/bin/env python3
"""One Research Centre job, run as its own process by rosetta_centre.py:  rosetta_job.py JOB.json
JOB: {"system": "megadrive", "mode": "independent|documented|combined", "profiles": ["name", ...], "games": ["file.md", ...]}
Each game is run once per profile, one after another (same game, same budget, same tools), so models can be compared.
Uses the existing researcher and the same research lock, pause and stop flags as `rosetta`. Launches nothing; talks only to the
endpoints configured in the profiles. Structured progress goes to stdout as lines starting with 'EVENT '."""
import json, os, sys, time, datetime, fcntl
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import local_researcher as R
import rosetta_research as RR
import rosetta_providers as P
import rosetta_systems as RS
import rosetta_context as C
import rosetta_lease as L
import rosetta_record as JR
import rosetta_verify as V

MODEL_WAIT = 1800   # seconds a job waits for Big Brain's model (a cold start may take 25 minutes); a running game ends the wait with its reason

SUPPORTED = {k: v['name'] for k, v in RS.PROFILES.items()}
def event(**k): print('EVENT ' + json.dumps(k), flush=True)

def documented_for(fname):
    """Previously documented discoveries for this exact file name: published codes and CALIBURN-catalogue entries."""
    notes = [f"published code: {e.get('description') or e.get('desc') or ''} {e['code']}".strip() for e in RR.published_md().get(os.path.basename(fname), [])[:8]]
    base = R.stem(fname)
    for path in RR.glob.glob(R.ROOT + '/discoveries/catalogue/*/*.json'):
        try: rec = json.load(open(path))
        except Exception: continue
        for d in rec.get('discoveries', []):
            if base in d.get('applies_to_files', []) or fname in d.get('applies_to_files', []):
                notes.append(f"catalogue: {d.get('title')} ({d.get('category')}): {str(d.get('activation'))[:120]}")
    return notes

def add_to_discoveries(r):
    """Findings of one run -> discoveries/megadrive/<game>/<sha8>/rosetta-local-<model>.json (format 1, the notes file CALIBURN's importer
    already reads). Identity and verification are separate fields: `revision.sha1` is the FULL SHA-1 of the exact file the model read
    (structured, not text in a note); `status` says how far it is established ('documented_not_verified' = the emulator reproduced a screen
    change, 'unverified_lead' = unproven); `tested` is never set, so nothing here can be imported as Verified. Appends only: an id already
    present is kept. Nothing here is ever applied or turned on."""
    out = os.path.join(R.ROOT, r['out'])
    try: findings = json.load(open(out + '/recipes.json'))
    except Exception: return 0
    if not findings: return 0
    sha = findings[0]['revision_sha1']; game = R.stem(r['file'])
    model = RR.slug(str(r.get('model') or 'model'))[:30]
    sysid = r.get('system') or 'megadrive'
    path = f"{R.ROOT}/discoveries/{sysid}/{RR.slug(game)}/{sha[:8]}/rosetta-local-{model}.json"
    os.makedirs(os.path.dirname(path), exist_ok=True)
    doc = json.load(open(path)) if os.path.exists(path) else {'format': 1, 'system': sysid, 'game': game,
                                                              'revision': {'name': game, 'sha1': sha}, 'discoveries': []}
    if doc['revision'].get('sha1') != sha: return 0   # never mix two revisions in one file
    have = {d['id'] for d in doc['discoveries']}; added = 0
    for f in findings:
        if f['revision_sha1'] != sha: continue
        repro = f['status'].startswith('screen')
        did = R.hashlib.sha1(f"local|{sha}|{f['title']}|{r.get('model')}".encode()).hexdigest()[:12]
        if did in have: continue
        doc['discoveries'].append({'id': did, 'rumour': f['title'], 'reveal': f['title'],
            'activate': {'kind': 'note', 'note': f['description'][:600] + '\n' + ('The emulator reproduced a screen change in a disposable session; a person has not confirmed it. '
                         if repro else 'An unproven lead from reading the game code. ') + 'Nothing here is applied automatically.'},
            'status': 'documented_not_verified' if repro else 'unverified_lead', 'verification': 'unverified',
            'origin': f"local research by {r.get('model')}"})
        added += 1
    tmp = path + '.tmp'; json.dump(doc, open(tmp, 'w'), indent=1); os.replace(tmp, path)
    return added

def big_brain(lease, prov, minutes, game, pname):
    """Holds Big Brain's model for the rest of the job when this provider is Big Brain's own address; any other provider is left alone.
    Returns (lease, None) to go on, or (lease, reason) when the model cannot be had now. The controller decides; the job never starts,
    stops or switches the model, and a lease is released when the job ends, however it ends."""
    if lease is not None and lease.held: return lease, None
    if not L.is_big_brain(prov.get('base_url')): return lease, None
    lease = L.Lease(f'research-centre-{os.getpid()}', int(minutes) + 10)
    say = lambda a: event(ev='resources', game=game, profile=pname, state=(a or {}).get('state'), gaming=bool((a or {}).get('gaming')),
                          waiting=bool((a or {}).get('waiting_for_resources')), text=L.why_not(a))
    event(ev='resources', game=game, profile=pname, state='requested', gaming=False, waiting=True, text='Asking Big Brain for its model.')
    ok, why = lease.wait(MODEL_WAIT, stopped=lambda: os.path.exists(RR.STOP), say=say)
    if ok:
        R.gpu_decision = L.decision   # while Big Brain's model is used, its controller alone says when a game has priority
        event(ev='resources', game=game, profile=pname, state='ready', gaming=False, waiting=False, text='Big Brain\'s model is ready.')
    return lease, (None if ok else why)

def keep_findings(rec, runs):
    """What earlier or cut-off runs of this job recorded goes into the record (experimental); what is there already is left alone."""
    for run in runs:
        try:
            with open(os.path.join(R.ROOT, run, 'recipes.json')) as f: rec.add_findings(run, json.load(f))
        except (OSError, ValueError): pass

def investigate(rec, lease, fname, minutes, **how):
    """The engine's investigation with this job's own conversation: less is sent at each step, a model that does not answer is asked
    again inside the budget, and the run's folder is in the record from its first moment, so a killed job loses nothing."""
    game, ask, gate = R.Game, R.ask, R.gate; runs = rec.doc.setdefault('runs', [])
    def started(*a, **k):
        g = game(*a, **k); runs.append(os.path.relpath(g.out, R.ROOT)); rec._write(); return g
    def again(count, wait, why):
        rec.doc['retries'] = rec.doc.get('retries', 0) + 1
        rec.progress(f'The model did not answer; asking again in {wait} seconds.'); event(ev='retry', count=rec.doc['retries'], text=why)
    def ready():
        if os.path.exists(RR.STOP): raise RR.Stop()
        waiting()   # a game that has just started: wait for its end, outside the budget
        if lease is not None and lease.held: lease.again(min(60, max(1, talk.until - time.time())))
    def waiting(): t = gate(); talk.until += t; return t
    talk = C.Talk(ask, time.time() + minutes * 60, lambda: os.path.join(R.ROOT, runs[-1]) if runs else None, again=again, ready=ready,
                  step=lambda n: rec.progress(f'The model is investigating the game in the emulator (step {n}).'))
    R.Game, R.ask, R.gate = started, talk, waiting
    try: return R.investigate(fname, minutes=minutes, **how)
    finally:
        R.Game, R.ask, R.gate = game, ask, gate; keep_findings(rec, runs)
        if talk.tokens: rec.doc['tokens_per_step'] = round(sum(talk.tokens) / len(talk.tokens))

def close_record(rec, r, minutes):
    """After a run: its findings go into the record as experimental, then the targeted check, then the final state. A screen that
    merely changed stays experimental, and so does a value that merely holds (rosetta_verify.HOLDING_PROVES); this route proves nothing by itself."""
    try: found = json.load(open(os.path.join(R.ROOT, r['out'], 'recipes.json')))
    except Exception: found = []
    run = r.get('out') or ''
    rec.add_findings(run, found)
    rec.set('verifying')
    source = {f'{run}#{n}': f for n, f in enumerate(found, 1)}
    def check(f):
        """A finding is checked only when the engine named the value it is about (`recipe.watch`) and ran its experiment at least
        twice (`verify_runs`: the experiments' file prefixes). Everything else stays experimental."""
        src = source.get(f['id']) or {}; watch = (src.get('recipe') or {}).get('watch') or {}; runs = src.get('verify_runs') or []
        kind = (src.get('recipe') or {}).get('verify_kind') or (V.VALUE_HOLDS if 'addr' in watch else None)
        if kind is None: return None
        f['kind'] = kind
        if V.not_yet(kind): f['verification'] = V.not_yet(kind); return None
        if 'addr' not in watch or len(runs) < V.MIN_RUNS: return None
        if not isinstance(src.get('verify_alive'), list) or not isinstance(src.get('verify_same_start'), list): return None   # no screen comparison, no verdict
        size, mask = int(watch.get('size') or 1), 0x1ffff if r.get('system') == 'snes' else 0xffff
        at = int(watch['addr']) & mask
        if any(not at <= (int(w['addr']) & mask) < at + size for w in (src.get('recipe') or {}).get('ram_writes') or []):
            f['verification'] = 'the code also writes somewhere other than the watched value, so holding it proves nothing'; return None
        kept = f"verification-{f['id'].rsplit('#', 1)[-1]}.json"
        v = V.check([os.path.join(R.ROOT, p) for p in runs], int(watch['addr']), size, mask,
                    alive=src.get('verify_alive'), same_start=src.get('verify_same_start'), save_to=os.path.join(rec.dir, kept))
        f['evidence'] = kept; f['verification'] = v['why']
        if v['passed'] is True and not V.HOLDING_PROVES: f['verification'] += '. But ' + V.ONLY_HELD; return None
        return v['passed'] is True
    rec.finish(r.get('seconds') or 0, minutes, rec.prove(check))
    event(ev='record', game=os.path.basename(r.get('file') or ''), job_key=rec.key, state=rec.doc['state'], text=rec.doc['reason'])

def main(jobfile):
    job = json.load(open(jobfile)); mode = job['mode']
    if job['system'] not in SUPPORTED: sys.exit(f"{job['system']}: not supported yet. Only {', '.join(SUPPORTED.values())} has the disassembler and emulator tools.")
    # a game is a bare file name in the system's game folder, or an absolute path to a plain game file (from Blue's library)
    prof = RS.profile(job['system']); gdir = prof['games_dir']
    ok = lambda g: os.path.isfile(g) and not os.path.islink(g) if os.path.isabs(g) else bool(gdir) and g.endswith(prof['exts']) and os.sep not in g and os.path.isfile(os.path.join(gdir, g))
    games = [g for g in job['games'] if ok(g) and os.path.getsize(RS.game_path(gdir, g)) <= 8 << 20]
    profs = job.get('profiles', []) if mode != 'documented' else [None]
    if not games or not profs: sys.exit('nothing to do: choose at least one game' + ('' if mode == 'documented' else ' and one provider profile'))
    os.makedirs(RR.DIR, exist_ok=True)
    lock = open(RR.LOCK, 'w')
    try: fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError: sys.exit('research is already running (the `rosetta` loop or another job holds the lock)')
    open(RR.PIDF, 'w').write(str(os.getpid()))
    if mode == 'documented': R.set_provider({'name': 'documented', 'model': '-', 'base_url': 'http://127.0.0.1'})   # emulator only: no model, nothing to unload
    total, n, results, lease, current = len(games) * len(profs), 0, [], None, None
    budget = job.get('budget') or {}; total_minutes = budget.get('total_minutes'); began = time.time()
    event(ev='start', total=total, mode=mode, games=len(games), profiles=[p for p in profs if p])
    try:
        for fname in games:
            sha = R.hashlib.sha1(open(RS.game_path(gdir, fname), 'rb').read()).hexdigest()   # an absolute path works with no games folder set
            rec = None
            if mode != 'documented':   # a look with a model gets one permanent record per exact game and objective
                rec = JR.Record(RR.DIR, sha, {k: job.get(k) for k in ('system', 'mode', 'profiles', 'minutes', 'max_turns', 'objective', 'preset', 'budget')} | {'game': os.path.basename(fname)})
                before = rec.earlier(); blocked = None if job.get('again') else rec.blocked_by(before)
                if blocked:
                    n += len(profs); event(ev='skipped', game=os.path.basename(fname), job_key=rec.key, text=blocked); continue
                if total_minutes and time.time() - began >= total_minutes * 60:
                    n += len(profs); event(ev='skipped', game=os.path.basename(fname), job_key=rec.key, text='not started: the time set for the whole job is used up'); continue
                rec.begin(before); current = rec
            for pname in profs:
                n += 1
                if RR.os.path.exists(RR.STOP): raise RR.Stop()
                event(ev='item', i=n, total=total, game=os.path.basename(fname), profile=pname, mode=mode)
                RR.now(f'[{n}/{total}] {fname} / {pname or "documented"} / {mode}')
                if mode == 'documented':
                    entries = RR.published_md().get(os.path.basename(fname), []) if job['system'] == 'megadrive' else []   # published codes are collected for Mega Drive only
                    for line in documented_for(fname): print('   documented:', line[:200], flush=True)
                    t = time.time()
                    if entries: RR.try_published(fname, entries)
                    else: print('   no published codes for this exact file; nothing offered', flush=True)
                    r = {'file': fname, 'sha1': sha, 'model': None, 'findings': 0, 'reproduced': 0, 'seconds': round(time.time() - t),
                         'tokens_in': 0, 'tokens_out': 0, 'documented_entries': len(documented_for(fname))}
                else:
                    prov = P.get(pname); R.set_provider(prov)
                    minutes = budget.get('minutes_per_game') or job.get('minutes') or prov['minutes_per_game']
                    if budget.get('local_only', True) and not JR.is_local(prov.get('base_url')):   # a paid or remote service is never used by a job that did not switch this off on purpose
                        rec.set('failed', 'this provider is not a local model and the job allows local models only', failure_kind='other'); event(ev='error', game=fname, profile=pname, text=rec.doc['reason']); continue
                    rec.set('waiting_for_resources')
                    lease, why = big_brain(lease, prov, minutes, fname, pname)
                    if why == 'stopped': raise RR.Stop()
                    if why:   # a game has the graphics card: that is a pause, not a failure; anything else about the model is a failure of kind 'model'
                        gaming = bool((L.info() or {}).get('gaming'))
                        rec.set('paused' if gaming else 'failed', why, outcome='paused_for_game' if gaming else None, failure_kind='model')
                        event(ev='error', game=fname, profile=pname, text=why); continue
                    try: R.start_model()    # only checks the endpoint answers
                    except SystemExit as e: rec.set('failed', str(e)[:300], failure_kind='model'); event(ev='error', game=fname, profile=pname, text=str(e)); continue
                    if prov.get('tools_ok') is not True:
                        rec.set('failed', 'this model has not passed the tool-calling capability check', failure_kind='model'); event(ev='error', game=fname, profile=pname, text=rec.doc['reason']); continue
                    rec.set('running', lease=(lease.name if lease is not None and lease.held else None))
                    rec.progress('The model is investigating the game in the emulator.')
                    known = ''
                    if mode == 'combined':
                        notes = documented_for(fname)
                        if notes: known = ('\n\nSUPPORTING REFERENCE ONLY (previously documented for this exact file, untested here; verify in the code '
                                           'and the emulator, never just repeat):\n' + '\n'.join(notes))
                    obj = job.get('objective') or {}
                    if obj.get('instruction'):   # what the person asked to look for, in addition to the usual search; the emulator still decides what counts
                        known += "\n\nTHE PERSON'S OBJECTIVE FOR THIS GAME (" + str(obj.get('kind', ''))[:20] + "): " + str(obj['instruction'])[:700]
                    if before and before.get('state') in ('running', 'verifying'):   # cut off: the minutes it used still count
                        used = float((before.get('progress') or {}).get('minutes_used') or 0); rec.already_used(used); minutes -= used
                        if minutes < 1: rec.set('stopped', JR.BUDGET_USED, outcome='budget_used'); continue
                    keep_findings(rec, rec.doc.get('runs') or []); known += C.earlier_work(R.ROOT, rec.doc.get('runs') or [])
                    try: r = investigate(rec, lease, fname, minutes, max_turns=job.get('max_turns') or prov['max_turns'], known=known, system=job['system'])
                    except RR.Stop: raise   # the person pressed Stop: that is not an error
                    except Exception as ex:
                        gone = isinstance(ex, C.ModelGone) or C.passing(ex)
                        text = (P.redact(ex, prov) if gone else f'{type(ex).__name__}: {P.redact(ex, prov)}')[:300]; rec.set('failed', text, failure_kind='model' if gone else 'other'); event(ev='error', game=fname, profile=pname, text=text); continue
                    close_record(rec, r, minutes)
                try: r['catalogued'] = add_to_discoveries(r) if mode != 'documented' else 0
                except Exception as ex: r['catalogued'] = 0; print('   catalogue note not written:', ex, flush=True)
                r.update(profile=pname, mode=mode); results.append(r)
                RR.mark(f"centre:{pname}:{mode}:{sha}", **{k: v for k, v in r.items() if k != 'profile'})
                event(ev='result', **r)
        RR.now('job finished')
    except RR.Stop:
        RR.now('job stopped by you'); event(ev='stopped')
        if current is not None and current.doc['state'] not in ('done', 'stopped', 'failed', 'paused'): current.set('stopped', 'stopped by you')
    finally:
        if current is not None and current.doc['state'] not in ('done', 'stopped', 'failed', 'paused'): current.set('failed', 'the job ended before this game was finished')
        if lease is not None: lease.release()
        if len(profs) > 1 and results:
            os.makedirs(RR.DIR + '/centre', exist_ok=True)
            path = RR.DIR + f"/centre/compare-{datetime.datetime.now().strftime('%Y%m%dT%H%M%S')}.json"
            json.dump({'mode': mode, 'results': results}, open(path, 'w'), indent=1); event(ev='compare_saved', path=path)
        try: os.remove(RR.PIDF)
        except OSError: pass
        event(ev='end')

if __name__ == '__main__': main(sys.argv[1])
