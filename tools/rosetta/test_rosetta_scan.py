#!/usr/bin/env python3
"""Checks of the candidate narrowing (rosetta_scan.py). No emulator, no model:  python3 -I tools/rosetta/test_rosetta_scan.py"""
import json, os, sys, tempfile, unittest
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rosetta_scan as S

def ram(**at):
    b = bytearray(64)
    for k, v in at.items(): b[int(k[1:])] = v
    return bytes(b)

class ScanTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.path = self.tmp.name + '/set.json'
    def tearDown(self): self.tmp.cleanup()

    def test_repeated_narrowing_finds_the_counter_among_other_moving_bytes(self):
        # a10 = lives (3, 3, 2, 2, 1), a20 = a timer that always moves, a30 = something that fell once by chance
        self.assertEqual(S.start(self.path, ram(a10=3, a20=9, a30=5), base=0xFF0000)['left'], 64)
        self.assertEqual(S.narrow(self.path, ram(a10=3, a20=8, a30=5), 'same')['left'], 63)
        self.assertEqual(S.narrow(self.path, ram(a10=2, a20=7, a30=4), 'decreased_by', 1)['left'], 2)
        self.assertEqual(S.narrow(self.path, ram(a10=2, a20=6, a30=4), 'same')['left'], 2)
        out = S.narrow(self.path, ram(a10=1, a20=5, a30=4), 'decreased', note='second life lost')
        self.assertEqual((out['left'], out['candidates']), (1, [{'addr': 'FF000A', 'value': 1}]))
        self.assertEqual(out['steps'], ['start: 64', 'same: 63', 'decreased_by 1: 2', 'same: 2', 'decreased: 1'])

    def test_every_comparison_of_the_cheat_finder(self):
        for compare, n, new, kept in (('same', None, 5, True), ('changed', None, 5, False), ('increased', None, 6, True), ('decreased', None, 6, False),
                                      ('increased_by', 2, 7, True), ('increased_by', 2, 6, False), ('decreased_by', 1, 4, True), ('exact', 9, 9, True), ('exact', 9, 5, False)):
            S.start(self.path, ram(a0=5))
            left = S.narrow(self.path, ram(a0=new), compare, n)['candidates']
            self.assertEqual(any(c['addr'] == '000000' for c in left), kept, (compare, n, new))

    def test_the_model_sees_only_a_few_candidates_and_the_file_holds_them_all(self):
        out = S.start(self.path, bytes(4096))
        self.assertEqual((out['left'], len(out['candidates'])), (4096, S.SHOWN))
        self.assertLess(len(json.dumps(out)), 600)
        self.assertEqual(len(json.load(open(self.path))['values']), 4096)

    def test_two_byte_values_and_bad_requests(self):
        S.start(self.path, bytes([1, 0, 0, 0]), size=2)
        self.assertEqual(S.narrow(self.path, bytes([0, 255, 0, 0]), 'decreased_by', 1)['candidates'], [{'addr': '000000', 'value': 255}])
        with self.assertRaises(ValueError): S.narrow(self.path, bytes(4), 'exact')
        with self.assertRaises(ValueError): S.narrow(self.path, bytes(4), 'about the same')
        with self.assertRaises(ValueError): S.start(self.path, bytes(4), size=3)

    def test_an_emptied_set_stays_empty_and_shows_the_step_that_emptied_it(self):
        S.start(self.path, bytes(8)); S.narrow(self.path, bytes(8), 'changed')
        out = S.narrow(self.path, bytes([1] * 8), 'changed')
        self.assertEqual((out['left'], out['steps'][-2:]), (0, ['changed: 0', 'changed: 0']))

if __name__ == '__main__': unittest.main()
