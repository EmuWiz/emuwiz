#!/usr/bin/env python3
"""Tests for the value search without a model. The emulator is a stand-in: a small 'game' whose lives are at FFFE12, which copies them
to FFC90B (memory it never reads back). No emulator, no game file, no network:  python3 -I tools/rosetta/test_rosetta_value_job.py"""
import json, os, sys, tempfile, unittest
from unittest import mock
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rosetta_record as JR
import rosetta_value_job as J

LIVES, COPY = 0xFE12, 0xC90B
SCRIPT = 'w10 shot right*9 shot right*9 shot w5'

class Game:
    """Plays the script: one life is lost before the second and the third checkpoint."""
    def __init__(self): self.runs, self.fail, self.die_at, self.hook, self.other_start = [], 0, None, None, False
    def __call__(self, work, name, script, system, writes=(), once=()):
        self.runs.append(name)
        if self.hook: self.hook(name)
        if self.die_at == len(self.runs): os._exit(9)
        if self.fail: self.fail -= 1; return {'error': 'no answer'}
        for side in ('control', 'test'):
            ram = bytearray(0x10000); ram[LIVES] = 3
            for shot in range(4):
                if shot in (1, 2): ram[LIVES] = max(0, ram[LIVES] - 1)
                ram[COPY] = ram[LIVES]
                if side == 'test':
                    for a, v in writes: ram[a & 0xffff] = v
                with open(f'{work}/shots/{name}-{side}{shot}.ram', 'wb') as f: f.write(ram)
                with open(f'{work}/shots/{name}-{side}{shot}.png', 'wb') as f: f.write(b'other' if self.other_start and side == 'test' else b'picture')
                if side == 'test' and shot == 0:
                    for a, v in once: ram[a & 0xffff] = v
        return {'checkpoints': [{'screen_percent_different': 0, 'test_screen_colours': 9}] * 4}

class ValueJobTest(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup); self.root = t.name
        self.rom = self.root + '/Game.md'
        with open(self.rom, 'wb') as f: f.write(b'not a game')
        self.game = Game(); R = self.root + '/research'
        for name, value in dict(RESEARCH=R, STOP=R + '/STOP', PAUSE=R + '/PAUSE', LOCK=R + '/lock', experiment=self.game, writes_once=lambda: True,
                                RETRY_WAITS=(0, 0), event=lambda **k: None).items():
            p = mock.patch.object(J, name, value); p.start(); self.addCleanup(p.stop)
    def start(self, **more):
        job = {'system': 'megadrive', 'game': self.rom, 'objective': {'kind': 'goal', 'goal_id': 'lives'}, 'script': SCRIPT,
               'compare': [['decreased'], ['decreased'], ['same']], 'budget': {'minutes_per_game': 10}, **more}
        with open(self.root + '/job.json', 'w') as f: json.dump(job, f)
        J.main(self.root + '/job.json')
    def record(self):
        d = self.root + '/research/jobs'
        with open(f'{d}/{os.listdir(d)[0]}/job.json') as f: return json.load(f)
    def states(self): return {c['address']: c['state'] for c in self.record()['candidates']}

    def test_only_memory_the_game_counts_with_is_proven(self):
        self.start(); d = self.record()
        self.assertEqual(self.states(), {'FFC90B': 'tested_no', 'FFFE12': 'tested_yes'})
        self.assertEqual([(f['code'], f['proof'], f['check_version']) for f in d['findings']], [('FFFE12:03', 'proven_in_emulator', JR.CHECK_VERSION)])
        self.assertEqual((d['state'], d['outcome']), ('done', 'found_proven'))
        self.assertIn('changed once to 5 it went on with 4, 3', d['findings'][0]['verification'])
        self.assertFalse([n for n in self.game.runs if n.startswith('hold-FFC90B')])   # refused before the held test, which it would pass
        n = len(self.game.runs); self.start(); self.assertEqual(len(self.game.runs), n)   # not looked for a second time

    def test_a_killed_job_goes_on_with_what_was_not_tested(self):
        pid = os.fork()
        if not pid:
            self.game.die_at = 5   # plain, two runs for the copy, one for the lives, then killed
            try: self.start()
            finally: os._exit(1)
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), 9)
        self.assertEqual(self.states(), {'FFC90B': 'tested_no', 'FFFE12': 'untested'})
        self.start()
        self.assertEqual(self.states(), {'FFC90B': 'tested_no', 'FFFE12': 'tested_yes'})
        self.assertFalse([n for n in self.game.runs if n.startswith('plain') or 'FFC90B' in n])

    def test_a_failed_emulator_run_is_tried_again_and_counted(self):
        self.game.fail = 2; self.start(); d = self.record()
        self.assertEqual((d['retries'], d['outcome']), (2, 'found_proven'))

    def test_an_emulator_that_keeps_failing_ends_as_failed_and_may_be_tried_again(self):
        self.assertEqual(J.plain_reason('Traceback\n  File x\n    ^^^\nOSError: no core\n'), 'the emulator could not run the game: OSError: no core')
        self.game.fail = 99; self.start(); d = self.record()
        self.assertEqual((d['state'], d['outcome'], d['failure_kind'], d['can_retry'], len(self.game.runs)), ('failed', 'failed', 'emulator', True, 3))
        self.game.fail = 0; self.start(); self.assertEqual(self.record()['outcome'], 'found_proven')

    def test_pause_keeps_the_work_and_a_new_start_goes_on(self):
        def pause(name):
            if name.startswith('once-FFC90B') and name.endswith('b'): open(J.PAUSE, 'w').close()
        self.game.hook = pause; self.start(); d = self.record()
        self.assertEqual((d['state'], d['reason'], d['can_retry']), ('paused', 'paused by you', True))
        self.assertEqual(self.states(), {'FFC90B': 'tested_no', 'FFFE12': 'untested'})
        self.game.hook = None; os.remove(J.PAUSE); self.start()
        self.assertEqual(self.record()['outcome'], 'found_proven')

    def test_an_engine_that_cannot_write_once_is_a_failure_and_not_nothing_found(self):
        with mock.patch.object(J, 'writes_once', lambda: False): self.start()
        self.assertEqual((self.record()['outcome'], self.record()['can_retry'], self.game.runs), ('failed', True, []))

    def test_what_an_older_check_passed_is_tested_again(self):
        self.start(); d = self.record(); path = f"{self.root}/research/jobs/{d['job_key']}/job.json"
        d['findings'][0].update(proof='verified', check_version=2); d['findings'].append({'id': 'value#FFC90B', 'proof': 'verified', 'code': 'FFC90B:03'})
        for c in d['candidates']: c['state'] = 'tested_yes'
        with open(path, 'w') as f: json.dump(d, f)
        self.start()
        self.assertEqual(self.states(), {'FFC90B': 'tested_no', 'FFFE12': 'tested_yes'})
        self.assertEqual({f['id']: f['proof'] for f in self.record()['findings']}, {'value#FFFE12': 'proven_in_emulator'})

    def test_a_different_picture_at_the_start_is_refused_even_when_the_engine_rounds_it_to_zero(self):
        self.game.other_start = True; self.start()
        self.assertEqual(set(self.states().values()), {'tested_no'}); self.assertEqual(self.record()['outcome'], 'nothing_found')

    def test_nothing_this_job_writes_calls_a_finding_verified_or_names_the_goal_as_proven(self):
        self.start(); d = self.record(); f = d['findings'][0]
        self.assertNotIn('"verified"', json.dumps(d)); self.assertNotIn('lives', f['title']); self.assertEqual(f['looked_for'], 'lives')

    def test_asked_for_again_everything_is_tested_again(self):
        self.start(); n = len(self.game.runs); self.start(again=True)
        self.assertEqual(len(self.game.runs), 2 * n); self.assertEqual(len(self.record()['findings']), 1)

    def test_other_button_presses_are_a_new_look_after_nothing_was_found(self):
        self.start(compare=[['increased'], ['increased']]); self.assertEqual(self.record()['outcome'], 'nothing_found')
        n = len(self.game.runs); self.start(compare=[['increased'], ['increased']]); self.assertEqual(len(self.game.runs), n)
        self.start(); self.assertEqual(self.record()['outcome'], 'found_proven')

    def test_the_first_kept_checkpoint_of_a_long_script(self):
        self.assertEqual([J.first_kept('shot ' * n) for n in (1, 3, 4, 6)], [0, 0, 1, 3])

if __name__ == '__main__': unittest.main()
