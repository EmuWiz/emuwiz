#!/usr/bin/env python3
"""Targeted check of one cheat for a goal such as lives, health or money.

The question is narrow on purpose: on the same game file and the same button presses, does the watched value FALL without the
code and HOLD with it, every time it is tried? The emulator experiment already saves the game's memory at each checkpoint for the
untouched run ('control') and the run with the code ('test'); this file only reads those and decides. It starts no emulator and
no model, and it never says 'verified' for a screen that merely looks different. Today even a passed check is only evidence
(see HOLDING_PROVES)."""
import json, os

# A value that holds is evidence, never proof. Seen with a real game (Sonic, 14 candidate addresses): a code that writes the byte every
# frame makes it hold whether or not the game uses it, so 10 of 11 passes were not the lives at all (sprite data, unused bytes).
# So a passed check() alone leaves the finding experimental. 'Proven in the emulator' needs check_counts() as well: the game itself goes on
# from a number written a single time (rosetta_value_job.py does both). Even that does not say WHAT the game counts there: a timer or another
# counter that falls at the same moment passes too, so no title may name lives, health or money as proven.
HOLDING_PROVES = False
ONLY_HELD = 'the value holds with the code on, but that does not show that the game uses this value; it stays experimental until a person confirms it'

MIN_RUNS = 2   # a single run proves nothing: the same result is needed at least twice

# One verification record, one judge per kind of objective. Only the first exists; the others are named so a finding of that kind
# says plainly why it stays experimental instead of being judged by the wrong test ("the screen changed" is never a test).
VALUE_HOLDS = 'value_holds'
KINDS = {
    VALUE_HOLDS: 'infinite resources (lives, health, money, time): the value falls without the code and holds with it',
    'state_reached': 'unlocks and level selection: a game state that cannot be reached without the code is reached with it, twice from the same start',
    'screen_reached': 'debug menus and hidden content: a named screen is reached with the code and not without, told by game state or a recognisable screen, not by a changed picture',
}
def not_yet(kind):
    """Why a finding of this kind gets no automatic verdict, or None when a judge exists for it."""
    if kind == VALUE_HOLDS: return None
    if kind in KINDS: return 'this kind of discovery cannot be verified automatically yet (' + KINDS[kind].split(':')[0] + '); it stays experimental until a person confirms it'
    return 'this kind of discovery has no check; it stays experimental'

def value(ram, addr, size=1, mask=0xffff):
    """The big-endian value of `size` bytes at `addr` in one saved memory image, or None when it is not inside it."""
    at = addr & mask
    if size not in (1, 2, 4) or at + size > len(ram): return None
    return int.from_bytes(ram[at:at + size], 'big')

def read_run(prefix, addr, size=1, mask=0xffff):
    """{'control': [v0, v1, ...], 'test': [...]} from the files one experiment left: <prefix>-control<i>.ram and <prefix>-test<i>.ram."""
    out = {}
    for side in ('control', 'test'):
        vals, i = [], 0
        while os.path.isfile(f'{prefix}-{side}{i}.ram') and not os.path.islink(f'{prefix}-{side}{i}.ram'):
            with open(f'{prefix}-{side}{i}.ram', 'rb') as f: vals.append(value(f.read(), addr, size, mask))
            i += 1
        out[side] = vals
    return out

def judge(runs, alive=None, same_start=None):
    """runs: one {'control': [...], 'test': [...]} per repetition. Returns {'passed': bool, 'why': sentence, 'runs': runs}.
    Passes only when, in every repetition: the value was read at two or more checkpoints on both sides, it ends LOWER than it began
    without the code, with the code it starts no lower than the game's own start and never goes below that, and every repetition
    gave the same numbers. `alive` and `same_start` (one bool per repetition, from the experiment's own screen comparison: the game
    still runs at the end, and the first checkpoint's picture is identical with and without the code) must be true where they are
    given. The second matters: a code that sends the game somewhere else also 'keeps' the value, because the loss never happens."""
    no = lambda why: {'passed': False, 'why': why, 'runs': runs}
    if len(runs) < MIN_RUNS: return no(f'tried {len(runs)} time(s); the same result is needed at least {MIN_RUNS} times')
    for r in runs:
        c, t = r.get('control') or [], r.get('test') or []
        if len(c) < 2 or len(t) < 2 or len(c) != len(t): return no('the value was not read at two or more checkpoints on both sides')
        if any(v is None for v in c + t): return no('the watched address is outside the saved memory')
        if t[0] < c[0]: return no('the code made the value lower than the game starts with')
        if not c[-1] < c[0]: return no('without the code the value did not fall, so these button presses do not test it')
        if min(t) < t[0]: return no('with the code the value still fell')
    if any(r != runs[0] for r in runs[1:]): return no('the repetitions gave different numbers')
    if alive is not None and not (len(alive) == len(runs) and all(a is True for a in alive)): return no('the game did not keep running with the code on')
    if same_start is not None and not (len(same_start) == len(runs) and all(a is True for a in same_start)):
        return no('with the code on the game already looked different before the test began, so it was not the same test')
    c, t = runs[0]['control'], runs[0]['test']
    return {'passed': True, 'runs': runs,
            'why': f'without the code the value fell from {c[0]} to {c[-1]}; with the code it stayed at {t[0]} or above; the same in {len(runs)} tries'}

NOT_ITS_OWN = 'the game did not go on from the number that was written, so it does not keep the value here'

def judge_counts(runs, written, alive=None, same_start=None, point=0):
    """Does the game itself use this memory? runs: one {'control', 'test'} per repetition; in repetition i the number written[i] was put
    there ONCE, right after the first checkpoint, and never again. Passes only when the game went on from that number: at every later
    checkpoint the value is exactly as much higher (or lower) as the written number was, for at least two different numbers. Memory the
    game merely copies something into goes back to the game's own number, which is what a held value can never show. `point` is the
    checkpoint after which the number was written: 0 = the first, a later one = the same proof from another moment of the game."""
    no = lambda why: {'passed': False, 'why': why, 'runs': runs, 'written': list(written)}
    if len(runs) < MIN_RUNS or len(runs) != len(written) or len(set(written)) != len(written): return no('it needs at least two tries with different numbers')
    each = [judge_session(r, n, alive[i] if alive is not None and len(alive) == len(runs) else alive is None, same_start[i] if same_start is not None and len(same_start) == len(runs) else same_start is None, point)
            for i, (r, n) in enumerate(zip(runs, written))]
    bad = next((e for e in each if not e['passed']), None)
    if bad: return no(bad['why'])
    if any(r['control'] != runs[0]['control'] for r in runs[1:]): return no('the repetitions gave different numbers')
    return {'passed': True, 'runs': runs, 'written': list(written),
            'why': f"the game counts {_show(runs[0]['control'])} on its own; " + ' and '.join(f"changed once to {n} it went on with {_show(r['test'][point + 1:])}" for r, n in zip(runs, written))}

def _show(v): return ', '.join(map(str, v))

def judge_session(run, n, alive, same_start, point=0):
    """One session of the proof above: the number `n` was written once, after checkpoint `point`."""
    no = lambda why: {'passed': False, 'why': why, 'run': run}
    c, t = run.get('control') or [], run.get('test') or []
    if len(c) < 2 or len(t) != len(c): return no('the value was not read at two or more checkpoints on both sides')
    if any(v is None for v in c + t): return no('the watched address is outside the saved memory')
    if not 0 <= point < len(c) - 1: return no('nothing was seen after the number was written')
    if t[:point + 1] != c[:point + 1] or n == c[point]: return no('the two games did not start from the same value, or nothing was changed')
    if not c[-1] < c[point]: return no('without a change the value did not fall, so these button presses do not test it')
    if any(t[i] - c[i] != n - c[point] for i in range(point + 1, len(c))): return no(NOT_ITS_OWN)
    if alive is not True: return no('the game did not keep running after the change')
    if same_start is not True: return no('the game already looked different before the change, so it was not the same test')
    return {'passed': True, 'run': run, 'why': f'changed once to {n} at the number {c[point]}, the game went on with {_show(t[point + 1:])} instead of {_show(c[point + 1:])}'}

def check_counts(prefixes, written, addr, size=1, mask=0xffff, alive=None, same_start=None, point=0):
    """judge_counts for the experiments whose files start with each of `prefixes`."""
    verdict = judge_counts([read_run(p, addr, size, mask) for p in prefixes], written, alive, same_start, point)
    verdict.update(address=addr, size=size, point=point, experiments=[os.path.basename(p) for p in prefixes])
    return verdict

def check(prefixes, addr, size=1, mask=0xffff, alive=None, same_start=None, save_to=None):
    """Judges the experiments whose files start with each of `prefixes`. The verdict, with every number it rests on, is written to
    `save_to` (beside the job record) so the evidence stays with the result. Returns the verdict."""
    verdict = judge([read_run(p, addr, size, mask) for p in prefixes], alive, same_start)
    verdict.update(kind=VALUE_HOLDS, address=addr, size=size, experiments=[os.path.basename(p) for p in prefixes])
    if save_to:
        tmp = save_to + '.tmp'
        with open(tmp, 'w') as f: json.dump(verdict, f, indent=1)
        os.replace(tmp, save_to)
    return verdict
