#!/usr/bin/env python3
"""Checks of the targeted verification (rosetta_verify.py). No emulator, no model:  python3 -I tools/rosetta/test_rosetta_verify.py"""
import json, os, sys, tempfile, unittest
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rosetta_verify as V

FALLS, HOLDS = [3, 3, 2], [3, 3, 3]
run = lambda c=FALLS, t=HOLDS: {'control': list(c), 'test': list(t)}

class JudgeTest(unittest.TestCase):
    def test_a_value_that_falls_without_the_code_and_holds_with_it_twice_passes(self):
        v = V.judge([run(), run()], alive=[True, True])
        self.assertTrue(v['passed']); self.assertIn('fell from 3 to 2', v['why']); self.assertIn('2 tries', v['why'])

    def test_one_try_is_never_enough(self):
        self.assertFalse(V.judge([run()])['passed'])

    def test_buttons_that_do_not_cost_the_value_prove_nothing(self):
        v = V.judge([run(c=[3, 3, 3]), run(c=[3, 3, 3])])
        self.assertFalse(v['passed']); self.assertIn('did not fall', v['why'])

    def test_a_code_that_lets_the_value_fall_fails(self):
        self.assertIn('still fell', V.judge([run(t=[3, 2, 3]), run(t=[3, 2, 3])])['why'])

    def test_a_value_that_rises_with_the_code_still_counts_as_held(self):
        self.assertTrue(V.judge([run(t=[3, 9, 9]), run(t=[3, 9, 9])])['passed'])

    def test_different_numbers_in_the_second_try_fail(self):
        self.assertIn('different numbers', V.judge([run(), run(c=[3, 2, 1])])['why'])

    def test_runs_that_start_apart_or_lack_checkpoints_or_addresses_fail(self):
        self.assertTrue(V.judge([run(t=[9, 9, 9]), run(t=[9, 9, 9])])['passed'])   # a code that sets a higher value and keeps it
        self.assertIn('lower than the game starts', V.judge([run(t=[1, 1, 1]), run(t=[1, 1, 1])])['why'])
        self.assertFalse(V.judge([run(c=[3], t=[3]), run(c=[3], t=[3])])['passed'])
        self.assertFalse(V.judge([run(c=[3, None, 2]), run(c=[3, None, 2])])['passed'])
        self.assertFalse(V.judge([run(t=[3, 3]), run(t=[3, 3])])['passed'])

    def test_a_game_that_died_with_the_code_on_fails(self):
        self.assertIn('did not keep running', V.judge([run(), run()], alive=[True, False])['why'])
        self.assertFalse(V.judge([run(), run()], alive=[True])['passed'])

    def test_a_code_that_changes_the_game_before_the_test_fails(self):
        self.assertIn('already looked different', V.judge([run(), run()], alive=[True, True], same_start=[True, False])['why'])
        self.assertTrue(V.judge([run(), run()], alive=[True, True], same_start=[True, True])['passed'])

    def test_only_the_value_kind_has_a_judge_and_the_others_say_so(self):
        self.assertIsNone(V.not_yet(V.VALUE_HOLDS))
        self.assertIn('cannot be verified automatically yet (debug menus and hidden content)', V.not_yet('screen_reached'))
        self.assertIn('unlocks and level selection', V.not_yet('state_reached'))
        self.assertIn('no check', V.not_yet('the screen changed'))

class CountsTest(unittest.TestCase):
    def test_only_a_game_that_goes_on_from_the_written_number_passes(self):
        game = [3, 2, 1, 1]; good = [run(game, [3, 4, 3, 3]), run(game, [3, 5, 4, 4])]
        v = V.judge_counts(good, [5, 6], [True, True], [True, True])
        self.assertTrue(v['passed']); self.assertIn('changed once to 5 it went on with 4, 3, 3', v['why'])
        bad = lambda runs, written=(5, 6), *more: self.assertFalse(V.judge_counts(runs, list(written), *more)['passed'])
        bad([run(game, game), run(game, game)])                    # the game put its own number back
        bad([run(game, [3, 5, 5, 5]), run(game, [3, 6, 6, 6])])     # nobody counts there after the change
        bad([good[0], good[0]], (5, 5)); bad(good[:1], (5,)); bad(good, (5, 6), [True, False]); bad(good, (5, 6), None, [False, True])
        bad([run([3, 3], [3, 5]), run([3, 3], [3, 6])])             # without a change it never fell

class FilesTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.dir = self.tmp.name
    def tearDown(self): self.tmp.cleanup()
    def write(self, name, side, values, addr=0xFF10, size=1):
        for i, v in enumerate(values):
            ram = bytearray(0x10000); ram[addr:addr + size] = v.to_bytes(size, 'big')
            with open(f'{self.dir}/{name}-{side}{i}.ram', 'wb') as f: f.write(ram)
        return f'{self.dir}/{name}'

    def test_the_saved_memory_of_two_experiments_is_read_judged_and_the_evidence_kept(self):
        for name in ('e1', 'e2'): self.write(name, 'control', FALLS); self.write(name, 'test', HOLDS)
        v = V.check([self.dir + '/e1', self.dir + '/e2'], 0xFFFF10, alive=[True, True], save_to=self.dir + '/verification-1.json')
        self.assertTrue(v['passed'])
        kept = json.load(open(self.dir + '/verification-1.json'))
        self.assertEqual((kept['passed'], kept['address'], kept['experiments'], kept['runs'][0]), (True, 0xFFFF10, ['e1', 'e2'], run()))

    def test_two_byte_values_and_missing_files(self):
        for name in ('e1', 'e2'): self.write(name, 'control', [500, 300], size=2); self.write(name, 'test', [500, 500], size=2)
        self.assertTrue(V.check([self.dir + '/e1', self.dir + '/e2'], 0xFF10, size=2)['passed'])
        self.assertFalse(V.check([self.dir + '/e1', self.dir + '/nothing'], 0xFF10, size=2)['passed'])
        self.assertIsNone(V.value(b'\x00' * 4, 3, size=2, mask=0xffff))

if __name__ == '__main__': unittest.main()
