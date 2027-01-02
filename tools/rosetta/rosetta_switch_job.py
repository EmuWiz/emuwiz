#!/usr/bin/env python3
"""Checks one existing code that switches something on (level select, debug menu, hidden content), with no model:  rosetta_switch_job.py JOB.json

JOB: {"mode": "switch_check", "system": "megadrive", "game": "/path/or/name.md", "entry": {"id": "...", "title": "...", "code": "FF7E26:0001"},
      "scripts": [...button presses with 'shot's...] (optional), "budget": {"minutes_per_game": 5}}
What is shown: with the code, the same button presses lead to a clearly different screen, the same one from three fresh starts, and the
same number written to wrong addresses does not lead there. What is NOT shown: what that screen is. So the finding stays 'proven in the
emulator' with two pictures (with and without the code) for a person to look at. The entry itself is never changed; the proof is kept
in the job record beside it. Only the emulator sandbox of the research engine is used."""
import hashlib, json, os, re, sys, time
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
import rosetta_record as JR
import rosetta_systems as RS
import rosetta_value_job as J

CLEARLY = 5.0      # per cent of the screen that must differ at one checkpoint; less is a moving figure or a counter
FRESH = 3          # separately started sessions that must show the very same picture
WRONG = (0x10, -0x10, 0x100, -0x100)   # the same number this far away: two of these must not lead there
SCRIPTS = (        # presses that open a title, its menus, and the pause screen of most games; the first that shows something is used
    'w900 shot a w150 shot start w300 shot start w300',
    'w900 start w300 shot start w300 shot start w300 shot start w400',
    'w900 start w300 start w300 start w500 start w60 shot a+c*90 w60 shot down+a+c*40 w120 shot start w120')
CODE = re.compile(r'^(FF[0-9A-F]{4}|7[EF][0-9A-F]{4}):([0-9A-F]{2}|[0-9A-F]{4})$')
UNKNOWN_SCREEN = 'Not shown yet. Another screen appears with the code; the program cannot tell whether it is what the code is said to do. Look at the two pictures.'

def picture(prefix, side, i):
    try:
        with open(f'{prefix}-{side}{i}.png', 'rb') as f: return hashlib.sha256(f.read()).hexdigest()
    except OSError: return None

def moved(code, by):
    """The same number at another address of the same memory, or None when that is outside it."""
    a, v = code.split(':'); lo, hi = (0xFF0000, 0xFFFFFF) if a.startswith('FF') else (0x7E0000, 0x7FFFFF); n = int(a, 16) + by
    return f'{n:06X}:{v}' if lo <= n <= hi else None

def main(jobfile): J.locked(jobfile, work)

def work(jobfile):
    with open(jobfile) as f: job = json.load(f)
    entry = job.get('entry') or {}; code = str(entry.get('code') or '').upper(); system = job['system']
    if not CODE.match(code) or not re.fullmatch(r'[A-Za-z0-9_-]{1,64}', str(entry.get('id') or '')): sys.exit('this check is for a code that writes one place in memory')
    prof = RS.profile(system)
    if not os.path.isabs(job['game']) and not prof['games_dir']: sys.exit(f"no games folder is set for {prof['name']}; give the game's full path")
    game = RS.game_path(prof['games_dir'], job['game'])
    try:
        with open(game, 'rb') as f: data = f.read()
        sha = hashlib.sha1(data).hexdigest()
    except OSError as e: sys.exit(f'the game file cannot be read: {e.strerror}')
    title = str(entry.get('title') or '')[:100]; minutes = float((job.get('budget') or {}).get('minutes_per_game') or 5); began = time.time()
    request = {k: job.get(k) for k in ('system', 'mode', 'budget', 'entry', 'scripts')} | {'game': os.path.basename(game), 'objective': {'kind': 'question', 'text': f"Check the code {code} ({entry['id']}): {title}"}}
    rec = JR.Record(J.RESEARCH, sha, request); before = rec.earlier(); blocked = None if job.get('again') else rec.blocked_by(before)
    if blocked: J.event(ev='skipped', job_key=rec.key, text=blocked); return
    rec.begin(before); keep = rec.dir + '/work'
    for d in ('/rom', '/shots'): os.makedirs(keep + d, exist_ok=True)
    rom = f"{keep}/rom/{prof['rom_name']}"
    J.whole_copy(data, rom)
    run = J.runner(rec, keep, system, minutes, began); pid = os.getpid(); late = lambda: time.time() - began >= minutes * 60
    at = lambda name: f'{keep}/shots/{name}'
    def go(name, script, code):
        res = run(name, script, cheats=[code])
        if 'error' in res: raise RuntimeError(J.plain_reason(res['error']))
        return res['checkpoints']
    try:
        J.event(ev='item', i=1, total=1, game=os.path.basename(game), profile='no model'); rec.set('running'); best = None
        for n, script in enumerate(job.get('scripts') or SCRIPTS, 1):
            if late(): break
            rec.progress(f'Playing with and without the code, button presses {n}.'); cps = go(f'with-{pid}-{n}', script, code)
            # the checkpoint that differs most, where the game still shows a picture
            d, i = max(((c['screen_percent_different'], i) for i, c in enumerate(cps) if c['test_screen_colours'] > 2), default=(0, 0))
            if d >= CLEARLY: best = (d, i, script, f'with-{pid}-{n}'); break
        if best is None:
            if late(): return rec.set('stopped', JR.BUDGET_USED, outcome='budget_used')
            return rec.set('done', 'with these button presses the code showed no clearly different screen; nothing found (other presses may be needed)', outcome='nothing_found')
        d, i, script, first = best; want, plain = picture(at(first), 'test', i), picture(at(first), 'control', i); names = [first]
        rec.progress('Repeating it from fresh starts.')
        for k in range(1, FRESH): names.append(f'again-{pid}-{k}'); go(names[-1], script, code)
        repeats = [picture(at(x), 'test', i) == want and picture(at(x), 'control', i) == plain for x in names[1:]]
        if not (want and plain and all(repeats)):
            return rec.set('done', 'the different screen was not the same one again from a fresh start; nothing found', outcome='nothing_found')
        refused, led = [], []
        for by in WRONG:
            other = moved(code, by)
            if len(refused) >= J.CONTROLS or late(): break
            if other is None: continue
            rec.progress(f'Writing the same number to a wrong address ({other.split(":")[0]}).'); go(f'wrong-{pid}-{by & 0xffff:X}', script, other)
            (led if picture(at(f'wrong-{pid}-{by & 0xffff:X}'), 'test', i) == want else refused).append(other.split(':')[0])
        if led:
            return rec.set('done', f'a wrong address ({", ".join(led)}) leads to the same screen, so it does not show what this code does; nothing found', outcome='nothing_found')
        kept = f"switch-{entry['id']}.json"; said = (f'With the code {d} per cent of the screen is different after the same button presses; the same picture came again from {FRESH} fresh starts, '
                                                      f'and never without the code.')
        evidence = {'code': code, 'script': script, 'checkpoint': i, 'percent_different': d, 'sessions': names, 'picture_with': want, 'picture_without': plain, 'wrong_addresses': refused}
        with open(f'{rec.dir}/{kept}.tmp', 'w') as f: json.dump(evidence, f, indent=1)
        os.replace(f'{rec.dir}/{kept}.tmp', f'{rec.dir}/{kept}')
        shown = {}   # both pictures beside the record under plain names, as the page reads them
        for side, word in (('test', 'with'), ('control', 'without')):
            shown[side] = f"switch-{entry['id']}-{word}.png"
            with open(f'{at(first)}-{side}{i}.png', 'rb') as f: J.whole_copy(f.read(), f'{rec.dir}/{shown[side]}')
        fid = f"entry#{entry['id']}"; earlier = next((f for f in rec.doc['findings'] if f['id'] == fid), {})
        finding = {**{k: earlier[k] for k in ('confirmed_by_owner',) if k in earlier}, 'id': fid, 'entry_id': entry['id'], 'title': 'With this code another screen appears', 'looked_for': title,
                   'proof': JR.PROVEN, 'check_version': JR.CHECK_VERSION, 'kind': 'screen_reached', 'reproduced': True, 'code': code, 'verification': said, 'evidence': kept,
                   'picture': shown['test'], 'picture_without': shown['control'],
                   'criteria': {'game_version': {'met': True, 'sha1': sha, 'text': 'The proof ran on this exact file; it is only valid for a file with this checksum.'},
                                'intended_effect': {'met': False, 'text': UNKNOWN_SCREEN},
                                'repeatability': {'met': True, 'text': f'The same picture from {FRESH} separately started games.'},
                                'negative_controls': {'met': len(refused) >= J.CONTROLS, 'addresses': refused, 'text': f'The same number at {", ".join(refused)} did not lead to this screen.' if refused else 'No wrong address was tried: the time was used up.'}}}
        rec.doc['findings'] = [f for f in rec.doc['findings'] if f['id'] != fid] + [finding]; rec.promote(finding)
        rec.set('done', '1 proven in the emulator: look at the two pictures', outcome='found_proven')
    except J.Ended as e: rec.set(str(e), 'paused by you' if str(e) == 'paused' else 'stopped by you')
    except RuntimeError as e: rec.set('failed', str(e), failure_kind='emulator')
    except OSError as e: rec.set('failed', f'a file could not be written or read: {e.strerror}', failure_kind='storage')
    finally:
        if rec.doc['state'] not in ('done', 'stopped', 'failed', 'paused'): rec.set('failed', 'the job ended before it was finished', failure_kind='other')
        J.event(ev='record', job_key=rec.key, state=rec.doc['state'], outcome=rec.doc['outcome'], text=rec.doc['reason'])

if __name__ == '__main__': main(sys.argv[1])
