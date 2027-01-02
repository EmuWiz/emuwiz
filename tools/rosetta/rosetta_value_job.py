#!/usr/bin/env python3
"""Finds and verifies a 'keep this value' cheat (lives, health, money, time) with no model:  rosetta_value_job.py JOB.json

JOB: {"system": "megadrive", "game": "/path/or/name.md", "objective": {"kind": "goal", "goal_id": "lives"},
      "script": "w620 start w300 shot right*1200 shot right*1500 shot",   # button presses with a 'shot' before and after each loss
      "compare": [["same"], ["decreased_by", 1]],   # what a player sees from one checkpoint to the next; default: it fell every time
      "budget": {"minutes_per_game": 10}}
The engine keeps the last four checkpoints of a script. `compare` must come from what is seen on the screen, never from a known address.
Steps, each written to the job record (research/jobs/<key>/job.json) before the next begins, so a job that is killed, times out or
is paused goes on where it stopped and repeats nothing that finished:
  1. play the script once on the untouched game and keep the memory at every 'shot';
  2. narrow every memory address to those that fell at every loss (rosetta_scan.py, the Cheat Finder's comparisons);
  3. for each candidate: hold it at its starting value, play the same script in two separately started sessions, and let
     rosetta_verify.py judge (falls without, holds with, same start picture, game still running, both sessions agree).
Only the emulator sandbox of the research engine is used (mdsb.sh + local_experiment.py beside this file). No model, no network."""
import hashlib, json, os, shutil, subprocess, sys, time
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
import rosetta_record as JR
import rosetta_scan as S
import rosetta_verify as V
import rosetta_systems as RS

ROOT = os.path.dirname(HERE); RESEARCH = ROOT + '/research'
MAX_CANDIDATES = 40   # more than this after narrowing means the script does not single the value out: stop and say so
def event(**k): print('EVENT ' + json.dumps(k), flush=True)

def experiment(work, name, script, system, writes=()):
    """One run of the engine's sandboxed experiment (untouched game and game with the writes). Returns its result or {'error': text}."""
    spec = {'system': system, 'script': script, 'out': f'{work}/shots/{name}', 'rom_patches': [], 'cheats': [], 'read_ram': [],
            'ram_writes': [{'addr': a, 'value': v} for a, v in writes]}
    with open(spec['out'] + '.json', 'w') as f: json.dump(spec, f)
    try: r = subprocess.run([HERE + '/mdsb.sh', work, 'python3', HERE + '/local_experiment.py', spec['out'] + '.json'], capture_output=True, text=True, timeout=900)
    except subprocess.TimeoutExpired: return {'error': 'the emulator did not finish in 15 minutes'}
    try: return json.loads(r.stdout.strip().splitlines()[-1])
    except Exception: return {'error': (r.stderr or r.stdout)[-300:] or 'the emulator gave no result'}

def main(jobfile):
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
    rec = JR.Record(RESEARCH, sha, {k: job.get(k) for k in ('system', 'objective', 'preset', 'budget', 'script')} | {'game': os.path.basename(game), 'mode': 'value_search'})
    before = rec.earlier(); blocked = None if job.get('again') else rec.blocked_by(before)
    if blocked: event(ev='skipped', job_key=rec.key, text=blocked); return
    rec.begin(before)
    if before and before.get('state') not in ('done', 'stopped', 'failed'):   # cut off or paused: the minutes already used still count
        used = float((before.get('progress') or {}).get('minutes_used') or 0); began -= used * 60; rec.already_used(used)
    keep = rec.dir + '/work'; os.makedirs(keep + '/rom', exist_ok=True); os.makedirs(keep + '/shots', exist_ok=True)   # kept with the record: a restart reuses what finished
    rom_path = f"{keep}/rom/{prof['rom_name']}"
    if not os.path.isfile(rom_path): shutil.copyfile(game, rom_path)
    out_of_time = lambda: time.time() - began >= minutes * 60
    try:
        rec.set('running'); setfile = rec.dir + '/candidates-set.json'
        if not rec.doc['candidates']:   # steps 1 and 2 are done once; a restart finds the candidates in the record
            rec.progress('Playing the game once without any change and saving its memory at each checkpoint.')
            res = experiment(keep, 'plain', job['script'], system)
            if 'error' in res: rec.set('failed', 'the emulator run failed: ' + res['error'][:200], failure_kind='emulator'); return
            rams = []
            while os.path.isfile(f'{keep}/shots/plain-control{len(rams)}.ram'):
                with open(f'{keep}/shots/plain-control{len(rams)}.ram', 'rb') as f: rams.append(f.read())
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
            with open(f'{keep}/shots/plain-control0.ram', 'rb') as f: hold = f.read()[addr & mask]
            names, results = [f"hold-{c['address']}-{os.getpid()}{s}" for s in 'ab'], []   # own names: an emulator left over from a killed job cannot write into this test
            for name in names: results.append(experiment(keep, name, job['script'], system, [(addr, hold)]))   # two separately started sessions
            if any('error' in r for r in results):
                rec.set('failed', 'the emulator run failed: ' + next(r['error'] for r in results if 'error' in r)[:200], failure_kind='emulator'); return
            kept = f"verification-{c['address']}.json"
            v = V.check([f'{keep}/shots/{name}' for name in names], addr, 1, mask, alive=[r['checkpoints'][-1].get('test_screen_colours', 0) > 2 for r in results],
                        same_start=[r['checkpoints'][0].get('screen_percent_different') == 0 for r in results], save_to=f'{rec.dir}/{kept}')
            if v['passed']:
                code = f'{addr:06X}:{hold:02X}'
                rec.doc['findings'].append({'id': f"value#{c['address']}", 'title': f"Keeps the value at {c['address']} ({(job.get('objective') or {}).get('goal_id') or 'value'})", 'proof': 'verified',
                                            'reproduced': True, 'kind': V.VALUE_HOLDS, 'verification': v['why'], 'evidence': kept, 'code': code,
                                            'picture': f"work/shots/{names[0]}.png"})
            rec.candidate(c['address'], c['description'] + ('' if v['passed'] else '; ' + v['why']), 'tested_yes' if v['passed'] else 'tested_no')
            event(ev='candidate', address=c['address'], passed=v['passed'], text=v['why'])
        verified = sum(f['proof'] == 'verified' for f in rec.doc['findings'])
        untested = sum(c['state'] == 'untested' for c in rec.doc['candidates'])
        if untested and not verified: rec.set('stopped', JR.BUDGET_USED, outcome='budget_used')
        elif verified: rec.set('done', f"{verified} verified" + (f', {untested} addresses not tested (budget used)' if untested else ''), outcome='found_verified')
        else: rec.set('done', 'every candidate was tested and none keeps the value; nothing found', outcome='nothing_found')
    except OSError as e:
        rec.set('failed', f'a file could not be written or read: {e.strerror}', failure_kind='storage')
    finally:
        if rec.doc['state'] not in ('done', 'stopped', 'failed', 'paused'): rec.set('failed', 'the job ended before it was finished', failure_kind='other')
        event(ev='record', job_key=rec.key, state=rec.doc['state'], outcome=rec.doc['outcome'], text=rec.doc['reason'])

if __name__ == '__main__': main(sys.argv[1])
