#!/usr/bin/env python3
"""Tests for the check of an existing code that switches something on. The emulator is a stand-in; no game file, no network:
python3 -I tools/rosetta/test_rosetta_switch_job.py"""
import json, os, sys, tempfile, unittest
from unittest import mock
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rosetta_record as JR
import rosetta_switch_job as S
import rosetta_value_job as J

class SwitchJobTest(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup); self.root = t.name; self.rom = self.root + '/Game.md'; self.played = []
        with open(self.rom, 'wb') as f: f.write(b'not a game')
        self.opens = lambda code, n: code == 'FF7E26:0001'; self.percent = 40.0; self.needs = ''; R = self.root + '/research'
        def experiment(work, name, script, system, cheats=(), **k):
            self.played.append((name, script, cheats[0])); menu = self.opens(cheats[0], len(self.played)) and self.needs in script
            for side in ('control', 'test'):
                for i in range(2):
                    with open(f'{work}/shots/{name}-{side}{i}.png', 'wb') as f: f.write(b'menu' if menu and side == 'test' and i == 1 else b'title')
            return {'checkpoints': [{'screen_percent_different': 0.0, 'test_screen_colours': 9}, {'screen_percent_different': self.percent if menu else 0.0, 'test_screen_colours': 9}]}
        for name, value in dict(RESEARCH=R, STOP=R + '/STOP', PAUSE=R + '/PAUSE', LOCK=R + '/lock', experiment=experiment, RETRY_WAITS=(0, 0), event=lambda **k: None).items():
            p = mock.patch.object(J, name, value); p.start(); self.addCleanup(p.stop)
    def start(self, **more):
        job = {'mode': 'switch_check', 'system': 'megadrive', 'game': self.rom, 'entry': {'id': '76a28f66d17c', 'title': 'Stage Select', 'code': 'FF7E26:0001'}, **more}
        with open(self.root + '/job.json', 'w') as f: json.dump(job, f)
        S.main(self.root + '/job.json'); d = self.root + '/research/jobs'
        with open(f'{d}/{os.listdir(d)[0]}/job.json') as f: return json.load(f)

    def test_another_screen_is_proven_with_two_pictures_and_never_verified(self):
        d = self.start(); f = d['findings'][0]
        self.assertEqual((f['proof'], d['outcome'], f['entry_id'], f['looked_for']), ('proven_in_emulator', 'found_proven', '76a28f66d17c', 'Stage Select'))
        self.assertEqual({k: v['met'] for k, v in f['criteria'].items()}, {'game_version': True, 'intended_effect': False, 'repeatability': True, 'negative_controls': True})
        self.assertNotIn('Stage Select', f['title']); self.assertEqual(len({c for _, _, c in self.played}), 3)   # the code and two wrong addresses
        for p, seen in (('picture', b'menu'), ('picture_without', b'title')):
            self.assertEqual(os.path.basename(f[p]), f[p])   # a plain name beside the record
            with open(f"{self.root}/research/jobs/{d['job_key']}/{f[p]}", 'rb') as shot: self.assertEqual(shot.read(), seen)

    def test_a_small_difference_or_none_proves_nothing(self):
        self.percent = 1.5; d = self.start(); self.assertEqual((d['outcome'], d['findings'], len(self.played)), ('nothing_found', [], len(S.SCRIPTS)))

    def test_later_button_presses_are_tried_when_the_first_show_nothing(self):
        self.needs = 'a+c*90'; self.assertEqual(self.start()['outcome'], 'found_proven')

    def test_a_screen_that_does_not_come_again_proves_nothing(self):
        self.opens = lambda code, n: n == 1; d = self.start(); self.assertEqual((d['outcome'], d['findings']), ('nothing_found', [])); self.assertIn('not the same one again', d['reason'])

    def test_a_wrong_address_that_leads_to_the_same_screen_proves_nothing(self):
        self.opens = lambda code, n: True; d = self.start(); self.assertEqual((d['outcome'], d['findings']), ('nothing_found', [])); self.assertIn('FF7E36', d['reason'])

    def test_it_is_not_done_twice_and_the_persons_word_is_kept_when_asked_again(self):
        d = self.start(); n = len(self.played); self.start(); self.assertEqual(len(self.played), n)
        JR.confirm(self.root + '/research', d['job_key'], 'entry#76a28f66d17c', True)
        self.assertIn('confirmed_by_owner', self.start(again=True)['findings'][0])

    def test_a_game_copy_cut_off_by_a_kill_is_never_played(self):
        d = self.start(); copy = f"{self.root}/research/jobs/{d['job_key']}/work/rom/game.md"
        with open(copy, 'wb') as f: f.write(b'not')
        self.start(again=True)
        with open(copy, 'rb') as f: self.assertEqual(f.read(), b'not a game')

    def test_wrong_addresses_stay_inside_the_memory_and_other_codes_are_refused(self):
        self.assertEqual((S.moved('FF0001:0018', -0x10), S.moved('FF0001:0018', 0x10), S.moved('FFFFFB:01', 0x10)), (None, 'FF0011:0018', None))
        with self.assertRaises(SystemExit): self.start(entry={'id': '../x', 'title': '', 'code': 'FF7E26:0001'})
        for code in ('ABCD-EFGH', 'FF0001:1+FF0002:1', '00FF12:01'):
            with self.assertRaises(SystemExit): self.start(entry={'id': 'x', 'title': '', 'code': code})

if __name__ == '__main__': unittest.main()
