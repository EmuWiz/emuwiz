#!/usr/bin/env python3
"""Finds memory the game counts with (lives, health, money, time) and proves that in the emulator, with no model:  rosetta_value_job.py JOB.json

JOB: {"system": "megadrive", "game": "/path/or/name.md", "objective": {"kind": "goal", "goal_id": "lives"},
      "script": "w620 start w300 shot right*1200 shot right*1500 shot",   # button presses with a 'shot' before and after each loss
      "compare": [["same"], ["decreased_by", 1]],   # what a player sees from one checkpoint to the next; default: it fell every time
      "budget": {"minutes_per_game": 10}}
The engine keeps the last four checkpoints of a script. `compare` must come from what is seen on the screen, never from a known address.
Steps, each written to the job record (research/jobs/<key>/job.json) before the next begins, so a job that is killed, times out or
is paused goes on where it stopped and repeats nothing that finished:
  1. play the script once on the untouched game and keep the memory at every 'shot';
  2. narrow every memory address to those that fell at every loss (rosetta_scan.py, the Cheat Finder's comparisons);
  3. for each candidate, in separately started sessions: write another number there ONCE (two different numbers, two sessions) and see
     that the game itself goes on counting from it; only then hold it at its starting value (two sessions) and see that it stays.
     rosetta_verify.py judges both. A held value alone proves nothing: it also 'holds' in memory the game does not use.
  4. for what passed, the four requirements of a verified result are collected, each with what was seen: the exact game file, two more
     fresh starts (one writes at a later moment of the game), named wrong addresses refused in the same run, and the effect that was asked
     for. rosetta_record.promote() is the only place that decides, and refuses when one is missing. The last one cannot be seen by this
     job yet (a counter is not yet "the lives"), so its findings stay 'proven in the emulator'.
An emulator run that fails is tried again by itself, a few times with growing pauses, inside the budget, and counted (`retries`).
Only the emulator sandbox of the research engine is used (mdsb.sh + local_experiment.py beside this file). No model, no network."""
import fcntl, hashlib, json, os, subprocess, sys, time
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
import rosetta_record as JR
import rosetta_scan as S
import rosetta_verify as V
import rosetta_systems as RS

ROOT = os.path.dirname(HERE); RESEARCH = ROOT + '/research'
STOP, PAUSE, LOCK = RESEARCH + '/STOP', RESEARCH + '/PAUSE', RESEARCH + '/lock'   # the same three the bridge and the model job use
RETRY_WAITS = (2, 10)   # seconds before the second and the third try of a failed emulator run
KEPT = 4   # checkpoints the engine keeps, the last ones of a script (it adds one at the end)
class Ended(Exception): pass   # the person paused or stopped the job
CONTROLS = 2   # so many named wrong addresses must be refused in the same run; up to CONTROL_TRIES are tried
CONTROL_TRIES = 6
NO_EFFECT_YET = 'Not shown yet. The game counts a value down here, but this check cannot see on the screen whether that is what was asked for, or a timer or another counter.'
MAX_CANDIDATES = 40   # more than this after narrowing means the script does not single the value out: stop and say so
def event(**k): print('EVENT ' + json.dumps(k), flush=True)

def writes_once():
    """Can the engine beside this file write a value a single time? An older one ignores the request, which would look like a refusal."""
    try:
        with open(HERE + '/local_experiment.py') as f: return 'ram_once' in f.read()
    except OSError: return False

def plays(job):
    """What was looked at: the button presses and what was seen between them. Another script is a new look at the same question."""
    return {'script': ' '.join(str(job.get('script') or '').lower().split()), 'compare': job.get('compare')}

def first_kept(script):
    """Number of the first checkpoint the engine keeps, counted from the start of the script."""
    return max(0, script.lower().split().count('shot') + 1 - KEPT)

def same_picture(prefix):
    """Is the first checkpoint's picture the same file with and without the change? (The engine's percentage is rounded: a changed digit reads 0.0.)"""
    try:
        with open(prefix + '-control0.png', 'rb') as a, open(prefix + '-test0.png', 'rb') as b: return a.read() == b.read()
    except OSError: return False

def plain_reason(text):
    """The last line of what the emulator said, for a person: never a whole program trace."""
    lines = [l.strip() for l in str(text).splitlines() if l.strip()]
    return 'the emulator could not run the game' + (': ' + lines[-1][:140] if lines else '')

def runner(rec, keep, system, minutes, began):
    """run(name, script, **changes): one emulator run, tried again after a failure while the budget lasts."""
    def run(name, script, **changes):
        for wait in (*RETRY_WAITS, None):
            if os.path.exists(STOP): raise Ended('stopped')
            if os.path.exists(PAUSE): raise Ended('paused')
            res = experiment(keep, name, script, system, **changes)
            if 'error' not in res or wait is None or time.time() - began + wait >= minutes * 60: return res
            rec.doc['retries'] = rec.doc.get('retries', 0) + 1
            rec.progress(f'The emulator run failed; trying again in {wait} seconds.'); event(ev='retry', count=rec.doc['retries'], text=plain_reason(res['error'])); time.sleep(wait)
    return run

def experiment(work, name, script, system, writes=(), once=(), point=0, cheats=()):
    """One run of the engine's sandboxed experiment (untouched game and game with the writes). Returns its result or {'error': text}."""
    spec = {'system': system, 'script': script, 'out': f'{work}/shots/{name}', 'rom_patches': [], 'cheats': list(cheats), 'read_ram': [],
            'ram_writes': [{'addr': a, 'value': v} for a, v in writes],
            'ram_once': [{'addr': a, 'value': v, 'after_shot': first_kept(script) + point} for a, v in once]}
    with open(spec['out'] + '.json', 'w') as f: json.dump(spec, f)
    try: r = subprocess.run([HERE + '/mdsb.sh', work, 'python3', HERE + '/local_experiment.py', spec['out'] + '.json'], capture_output=True, text=True, timeout=900)
    except subprocess.TimeoutExpired: return {'error': 'the emulator did not finish in 15 minutes'}
    try: return json.loads(r.stdout.strip().splitlines()[-1])
    except Exception: return {'error': (r.stderr or r.stdout)[-1500:] or 'the emulator gave no result'}

def main(jobfile): locked(jobfile, work)

def whole_copy(data, path):
    """The file holds exactly these bytes: the play copy has the checksum in the record. One cut off by a kill is replaced, never used."""
    try:
        with open(path, 'rb') as f:
            if f.read() == data: return
    except OSError: pass
    with open(path + '.tmp', 'wb') as f: f.write(data)
    os.replace(path + '.tmp', path)

def locked(jobfile, work):
    os.makedirs(RESEARCH, exist_ok=True)
    with open(LOCK, 'a') as lock:   # one research job at a time, whichever kind
        try: fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError: sys.exit('research is already running')
        work(jobfile)

def work(jobfile):
    with open(jobfile) as f: job = json.load(f)
    system = job['system']; prof = RS.profile(system); base, mask = (0x7E0000, 0x1ffff) if system == 'snes' else (0xFF0000, 0xffff)
    if not os.path.isabs(job['game']) and not prof['games_dir']: sys.exit(f"no games folder is set for {prof['name']}; give the game's full path")
    game = RS.game_path(prof['games_dir'], job['game'])
    rec = None
    try:
        with open(game, 'rb') as f: rom = f.read()
    except OSError as e:
        sys.exit(f'the game file cannot be read: {e.strerror}')
    sha = hashlib.sha1(rom).hexdigest(); minutes = float((job.get('budget') or {}).get('minutes_per_game') or 10); began = time.time()
    rec = JR.Record(RESEARCH, sha, {k: job.get(k) for k in ('system', 'objective', 'preset', 'budget', 'script', 'compare')} | {'game': os.path.basename(game), 'mode': 'value_search'})
    before = rec.earlier(); blocked = None if job.get('again') else rec.blocked_by(before)
    ended = bool(before) and before.get('state') == 'done'
    other_script = bool(before) and before.get('state') != 'unreadable' and plays(before.get('request') or {}) != plays(job)
    if blocked and not (other_script and before.get('outcome') == 'nothing_found'): event(ev='skipped', job_key=rec.key, text=blocked); return
    if before and (other_script or ended): before['candidates'] = []   # asked for again, or with other button presses: everything is played and tested anew
    rec.begin(before)
    if before and before.get('state') not in ('done', 'stopped', 'failed'):   # cut off or paused: the minutes already used still count
        used = float((before.get('progress') or {}).get('minutes_used') or 0); began -= used * 60; rec.already_used(used)
    keep = rec.dir + '/work'; os.makedirs(keep + '/rom', exist_ok=True); os.makedirs(keep + '/shots', exist_ok=True)   # kept with the record: a restart reuses what finished
    rom_path = f"{keep}/rom/{prof['rom_name']}"
    whole_copy(rom, rom_path)
    out_of_time = lambda: time.time() - began >= minutes * 60
    play = runner(rec, keep, system, minutes, began); run = lambda name, **changes: play(name, job['script'], **changes)
    if before and before.get('retries'): rec.doc['retries'] = before['retries']
    try:
        if not writes_once(): rec.set('failed', 'the emulator tool in your research folder (tools/local_experiment.py) is too old for this check; nothing was tested. It needs the version that can write a value a single time', failure_kind='other'); return
        event(ev='item', i=1, total=1, game=os.path.basename(game), profile='no model')
        rec.set('running'); setfile = rec.dir + '/candidates-set.json'
        plain = 'plain-' + hashlib.sha256(json.dumps(plays(job)).encode()).hexdigest()[:8]   # files of another script are never read as this one's
        if not rec.doc['candidates']:   # steps 1 and 2 are done once; a restart finds the candidates in the record
            rec.progress('Playing the game once without any change and saving its memory at each checkpoint.')
            res = run(plain)
            if 'error' in res: rec.set('failed', plain_reason(res['error']), failure_kind='emulator'); return
            rams = []
            while os.path.isfile(f'{keep}/shots/{plain}-control{len(rams)}.ram'):
                with open(f'{keep}/shots/{plain}-control{len(rams)}.ram', 'rb') as f: rams.append(f.read())
            if len(rams) < 2: rec.set('failed', 'the script has fewer than two checkpoints (shot), so nothing can be compared', failure_kind='other'); return
            left = S.start(setfile, rams[0], base=base, note='before the first loss')
            compare = job.get('compare') or [['decreased']] * (len(rams) - 1)
            for i, ram in enumerate(rams[1:], 1):
                if i > len(compare): break
                if ram == rams[i - 1]: continue   # the closing checkpoint repeats the last one
                how, n = compare[i - 1][0], (compare[i - 1][1] if len(compare[i - 1]) > 1 else None)
                left = S.narrow(setfile, ram, how, n, note=f'checkpoint {i}')
                rec.progress(f'Comparing memory at checkpoint {i} ({how.replace("_", " ")}{"" if n is None else " " + str(n)}): {left["left"]} addresses still fit.', candidates_left=left['left'])
            if left['left'] == 0 or left['left'] > MAX_CANDIDATES:
                rec.set('done', ('no memory value fell at every loss in this script' if left['left'] == 0 else
                                 f'{left["left"]} values fell at every loss: the script does not single one out; add another loss') + '; nothing found', outcome='nothing_found'); return
            with open(setfile) as f: values = json.load(f)['values']
            start = {int(a): rams[0][int(a)] for a in values}
            # all in one write: a job killed here restarts with every candidate or with none, never with half of them
            rec.doc['candidates'] = [{'address': f'{base + a:06X}', 'description': f'moved as seen on the screen; starts at {start[a]}', 'state': 'untested'} for a in sorted(start)]
            rec.progress(f'{len(start)} addresses to test.', candidates_left=len(start))
        alive = lambda rs: [r['checkpoints'][-1].get('test_screen_colours', 0) > 2 for r in rs]
        same = lambda ns: [same_picture(f'{keep}/shots/{x}') for x in ns]
        def numbers(addr):
            """The game's own number at each checkpoint of the untouched run."""
            out = []
            while os.path.isfile(f'{keep}/shots/{plain}-control{len(out)}.ram'):
                with open(f'{keep}/shots/{plain}-control{len(out)}.ram', 'rb') as f: out.append(f.read()[addr & mask])
            return out
        todo = [c for c in rec.doc['candidates'] if c['state'] == 'untested']
        for n, c in enumerate(todo, 1):
            if out_of_time(): break
            addr = int(c['address'], 16); rec.progress(f"Testing address {c['address']} ({n} of {len(todo)} left to test).", candidates_left=len(todo) - n + 1)
            hold = numbers(addr)[0]
            other = [hold + d if hold + d < 256 else hold - d for d in (2, 3)]   # two numbers the game did not have
            # own names: an emulator left over from a killed job cannot write into this test
            names = [f"{kind}-{c['address']}-{os.getpid()}{s}" for kind in ('once', 'hold') for s in 'ab']; results = []; counts = v = None
            for i, name in enumerate(names):   # four separately started sessions; the second pair only when the game counts from the written number
                results.append(run(name, once=[(addr, other[i])]) if i < 2 else run(name, writes=[(addr, hold)]))
                if 'error' in results[-1]: rec.set('failed', plain_reason(results[-1]['error']), failure_kind='emulator'); return
                if i == 1:
                    counts = v = V.check_counts([f'{keep}/shots/{x}' for x in names[:2]], other, addr, 1, mask, alive=alive(results), same_start=same(names[:2]))
                    if not v['passed']: break
            kept = f"verification-{c['address']}.json"
            if counts['passed']:
                v = V.check([f'{keep}/shots/{x}' for x in names[2:]], addr, 1, mask, alive=alive(results[2:]), same_start=same(names[2:]))
                v['why'] = counts['why'] + '. Held: ' + v['why']
            with open(f'{rec.dir}/{kept}.tmp', 'w') as f: json.dump({'passed': v['passed'], 'why': v['why'], 'counts': counts, 'held': v if v is not counts else None}, f, indent=1)
            os.replace(f'{rec.dir}/{kept}.tmp', f'{rec.dir}/{kept}')
            fid = f"value#{c['address']}"; earlier = next((f for f in rec.doc['findings'] if f['id'] == fid), {})
            rec.doc['findings'] = [f for f in rec.doc['findings'] if f['id'] != fid]   # what an older check said about it is replaced; a refused one is no finding
            own = {k: earlier[k] for k in ('confirmed_by_owner',) if k in earlier}   # the person's own word is never lost
            if own and not v['passed']: rec.doc['findings'].append({'id': fid, 'title': earlier.get('title') or c['address'], 'proof': JR.EXPERIMENTAL, 'verification': v['why'], 'evidence': kept, **own})
            if v['passed']:
                code = f'{addr:06X}:{hold:02X}'
                rec.doc['findings'].append({**own, 'id': fid, 'title': f"The game counts down the value at {c['address']}", 'proof': JR.PROVEN, 'check_version': JR.CHECK_VERSION,
                                            'looked_for': (job.get('objective') or {}).get('goal_id') or (job.get('objective') or {}).get('text') or '', 'reproduced': True, 'kind': V.VALUE_HOLDS, 'verification': v['why'], 'evidence': kept, 'code': code,
                                            'picture': f'work/shots/{names[2]}-test{len(results[2]["checkpoints"]) - 1}.png'})
            rec.candidate(c['address'], c['description'] + ('' if v['passed'] else '; ' + v['why']), 'tested_yes' if v['passed'] else 'tested_no')
            event(ev='candidate', address=c['address'], passed=v['passed'], text=v['why'])
        def counts_again(addr, number, name, point=0):
            """One more separately started session of the write-once proof: (passed, the sentence, the verdict)."""
            res = run(name, once=[(addr, number)], point=point)
            if 'error' in res: return None, plain_reason(res['error']), {}
            v = V.judge_session(V.read_run(f'{keep}/shots/{name}', addr, 1, mask), number, alive([res])[0], same([name])[0], point)
            return v['passed'], v['why'], {'number': number, 'after_checkpoint': point, **v}
        for f in [f for f in rec.doc['findings'] if f['proof'] == JR.PROVEN and f['id'].startswith('value#') and not f.get('criteria')]:
            if out_of_time(): break
            addr = int(f['id'].split('#')[1], 16); own = numbers(addr); up = lambda v, d: v + d if v + d < 256 else v - d
            rec.progress(f"Repeating the proof for {f['id'].split('#')[1]} from fresh starts and trying wrong addresses.")
            # repeatability: a third number from the same moment, and one written at a later moment of the game
            later = next((p for p in range(1, len(own) - 1) if own[-1] < own[p]), None)
            again = [counts_again(addr, up(own[0], 4), f"again-{addr:06X}-{os.getpid()}a")]
            if later is not None: again.append(counts_again(addr, up(own[later], 3), f"again-{addr:06X}-{os.getpid()}b", later))
            good = len(again) == 2 and all(a[0] is True for a in again)
            # negative controls: what this run refused, filled up with other memory that also fell in the same play
            refused = [{'address': c['address'], 'why': V.NOT_ITS_OWN} for c in rec.doc['candidates'] if c['state'] == 'tested_no' and V.NOT_ITS_OWN in c['description']]
            known = {int(c['address'], 16) & mask for c in rec.doc['candidates']}
            if len(refused) < CONTROLS:
                with open(f'{keep}/shots/{plain}-control0.ram', 'rb') as a, open(f'{keep}/shots/{plain}-control{len(own) - 1}.ram', 'rb') as b: first, last = a.read(), b.read()
                fell = [i for i in range(len(first)) if last[i] < first[i] and i not in known]
                for i in fell[::max(1, len(fell) // CONTROL_TRIES)][:CONTROL_TRIES]:
                    if len(refused) >= CONTROLS or out_of_time(): break
                    passed, why, _ = counts_again(base + i, up(first[i], 2), f"wrong-{base + i:06X}-{os.getpid()}")
                    if passed is False and why == V.NOT_ITS_OWN: refused.append({'address': f'{base + i:06X}', 'why': why})
            name = f['id'].split('#')[1]
            f['criteria'] = {
                'game_version': {'met': True, 'sha1': sha.lower(), 'text': 'The proof ran on this exact file; it is only valid for a file with this checksum.'},
                'intended_effect': {'met': False, 'text': NO_EFFECT_YET},
                'repeatability': {'met': good, 'text': (f'Passed again from {len(again)} more fresh starts, one of them changed later in the game: ' if good else 'Not repeated successfully: ') + '; '.join(a[1] for a in again)},
                'negative_controls': {'met': len(refused) >= CONTROLS, 'addresses': refused[:12], 'text': (f'{len(refused)} wrong addresses that also fell were refused in the same run: ' + ', '.join(r['address'] for r in refused[:12])) if refused else 'No wrong address could be tried in this run.'}}
            extra = f['evidence'].replace('.json', '-criteria.json')
            with open(f'{rec.dir}/{extra}.tmp', 'w') as out: json.dump({'again': [a[2] for a in again], 'criteria': f['criteria']}, out, indent=1)
            os.replace(f'{rec.dir}/{extra}.tmp', f'{rec.dir}/{extra}'); f['criteria_evidence'] = extra
            gaps = rec.promote(f); rec.progress(f"{name}: " + ('all four requirements are met.' if not gaps else 'still missing for verified: ' + ', '.join(g.replace('_', ' ') for g in gaps) + '.'))
            event(ev='criteria', address=name, missing=gaps)
        verified = sum(f['proof'] == JR.VERIFIED for f in rec.doc['findings']); proven = sum(f['proof'] == JR.PROVEN for f in rec.doc['findings'])
        untested = sum(c['state'] == 'untested' for c in rec.doc['candidates'])
        if untested and not proven and not verified: rec.set('stopped', JR.BUDGET_USED, outcome='budget_used')
        elif verified: rec.set('done', f'{verified} verified, {proven} proven in the emulator', outcome='found_verified')
        elif proven: rec.set('done', f"{proven} proven in the emulator" + (f', {untested} addresses not tested (budget used)' if untested else ''), outcome='found_proven')
        else: rec.set('done', 'every candidate was tested and none keeps the value; nothing found', outcome='nothing_found')
    except Ended as e: rec.set(str(e), 'paused by you' if str(e) == 'paused' else 'stopped by you')
    except OSError as e:
        rec.set('failed', f'a file could not be written or read: {e.strerror}', failure_kind='storage')
    finally:
        if rec.doc['state'] not in ('done', 'stopped', 'failed', 'paused'): rec.set('failed', 'the job ended before it was finished', failure_kind='other')
        event(ev='record', job_key=rec.key, state=rec.doc['state'], outcome=rec.doc['outcome'], text=rec.doc['reason'])

if __name__ == '__main__': main(sys.argv[1])
