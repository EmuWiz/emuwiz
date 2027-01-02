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
An emulator run that fails is tried again by itself, a few times with growing pauses, inside the budget, and counted (`retries`).
Only the emulator sandbox of the research engine is used (mdsb.sh + local_experiment.py beside this file). No model, no network."""
import fcntl, hashlib, json, os, shutil, subprocess, sys, time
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

def experiment(work, name, script, system, writes=(), once=()):
    """One run of the engine's sandboxed experiment (untouched game and game with the writes). Returns its result or {'error': text}."""
    spec = {'system': system, 'script': script, 'out': f'{work}/shots/{name}', 'rom_patches': [], 'cheats': [], 'read_ram': [],
            'ram_writes': [{'addr': a, 'value': v} for a, v in writes],
            'ram_once': [{'addr': a, 'value': v, 'after_shot': first_kept(script)} for a, v in once]}
    with open(spec['out'] + '.json', 'w') as f: json.dump(spec, f)
    try: r = subprocess.run([HERE + '/mdsb.sh', work, 'python3', HERE + '/local_experiment.py', spec['out'] + '.json'], capture_output=True, text=True, timeout=900)
    except subprocess.TimeoutExpired: return {'error': 'the emulator did not finish in 15 minutes'}
    try: return json.loads(r.stdout.strip().splitlines()[-1])
    except Exception: return {'error': (r.stderr or r.stdout)[-1500:] or 'the emulator gave no result'}

def main(jobfile):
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
    if not os.path.isfile(rom_path): shutil.copyfile(game, rom_path)
    out_of_time = lambda: time.time() - began >= minutes * 60
    def checkpoint():
        if os.path.exists(STOP): raise Ended('stopped')
        if os.path.exists(PAUSE): raise Ended('paused')
    def run(name, **changes):
        """One emulator run, tried again after a failure while the budget lasts."""
        for wait in (*RETRY_WAITS, None):
            checkpoint(); res = experiment(keep, name, job['script'], system, **changes)
            if 'error' not in res or wait is None or time.time() - began + wait >= minutes * 60: return res
            rec.doc['retries'] = rec.doc.get('retries', 0) + 1
            rec.progress(f'The emulator run failed; trying again in {wait} seconds.'); event(ev='retry', count=rec.doc['retries'], text=plain_reason(res['error'])); time.sleep(wait)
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
        todo = [c for c in rec.doc['candidates'] if c['state'] == 'untested']
        for n, c in enumerate(todo, 1):
            if out_of_time(): break
            addr = int(c['address'], 16); rec.progress(f"Testing address {c['address']} ({n} of {len(todo)} left to test).", candidates_left=len(todo) - n + 1)
            with open(f'{keep}/shots/{plain}-control0.ram', 'rb') as f: hold = f.read()[addr & mask]
            alive = lambda rs: [r['checkpoints'][-1].get('test_screen_colours', 0) > 2 for r in rs]
            same = lambda ns: [same_picture(f'{keep}/shots/{x}') for x in ns]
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
            rec.doc['findings'] = [f for f in rec.doc['findings'] if f['id'] != f"value#{c['address']}"]   # what an older check said about it is replaced; a refused one is no finding
            if v['passed']:
                code = f'{addr:06X}:{hold:02X}'
                rec.doc['findings'].append({'id': f"value#{c['address']}", 'title': f"The game counts down the value at {c['address']}", 'proof': JR.PROVEN, 'check_version': JR.CHECK_VERSION,
                                            'looked_for': (job.get('objective') or {}).get('goal_id') or (job.get('objective') or {}).get('text') or '', 'reproduced': True, 'kind': V.VALUE_HOLDS, 'verification': v['why'], 'evidence': kept, 'code': code,
                                            'picture': f'work/shots/{names[2]}-test{len(results[2]["checkpoints"]) - 1}.png'})
            rec.candidate(c['address'], c['description'] + ('' if v['passed'] else '; ' + v['why']), 'tested_yes' if v['passed'] else 'tested_no')
            event(ev='candidate', address=c['address'], passed=v['passed'], text=v['why'])
        proven = sum(f['proof'] == JR.PROVEN for f in rec.doc['findings'])
        untested = sum(c['state'] == 'untested' for c in rec.doc['candidates'])
        if untested and not proven: rec.set('stopped', JR.BUDGET_USED, outcome='budget_used')
        elif proven: rec.set('done', f"{proven} proven in the emulator" + (f', {untested} addresses not tested (budget used)' if untested else ''), outcome='found_proven')
        else: rec.set('done', 'every candidate was tested and none keeps the value; nothing found', outcome='nothing_found')
    except Ended as e: rec.set(str(e), 'paused by you' if str(e) == 'paused' else 'stopped by you')
    except OSError as e:
        rec.set('failed', f'a file could not be written or read: {e.strerror}', failure_kind='storage')
    finally:
        if rec.doc['state'] not in ('done', 'stopped', 'failed', 'paused'): rec.set('failed', 'the job ended before it was finished', failure_kind='other')
        event(ev='record', job_key=rec.key, state=rec.doc['state'], outcome=rec.doc['outcome'], text=rec.doc['reason'])

if __name__ == '__main__': main(sys.argv[1])
