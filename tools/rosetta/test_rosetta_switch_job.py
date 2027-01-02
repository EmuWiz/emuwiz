#!/usr/bin/env python3
"""Tests for the check of an existing code that switches something on. The emulator is a stand-in; no game file, no network:
python3 -I tools/rosetta/test_rosetta_switch_job.py"""
import json, os, struct, sys, tempfile, unittest, zlib
from unittest import mock
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rosetta_record as JR
import rosetta_switch_job as S
import rosetta_value_job as J

def png(fill, lit=0, how=0, spots=(), size=(20, 20)):
    """A picture with `lit` white dots from the top left, or white dots at `spots`, written with one of the five row filters."""
    w, h = size; spots = set(spots); white = lambda x, y: (x, y) in spots or y * w + x < lit
    rows = [bytearray(b for x in range(w) for b in ((255,) * 3 if white(x, y) else (fill, fill, x & 255))) for y in range(h)]; out = b''
    for y, row in enumerate(rows):
        up = rows[y - 1] if y else bytearray(w * 3); out += bytes([how])
        for x in range(w * 3 if how else 0):
            a, b, c = row[x - 3] if x > 2 else 0, up[x], up[x - 3] if x > 2 else 0; q = a + b - c
            near = a if abs(q - a) <= abs(q - b) and abs(q - a) <= abs(q - c) else b if abs(q - b) <= abs(q - c) else c
            out += bytes([(row[x] - (0, a, b, (a + b) // 2, near)[how]) & 255])
        if not how: out += bytes(row)
    part = lambda n, d: struct.pack('>I', len(d)) + n + d + struct.pack('>I', zlib.crc32(n + d))
    return b'\x89PNG\r\n\x1a\n' + part(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + part(b'IDAT', zlib.compress(out)) + part(b'IEND', b'')
MENU = (png(9), png(9), png(9, 80), png(9)); STILL = (png(9),) * 4

# Seen in the emulator on 2 January 2027; only the changed dots, no picture of a game. King of the Monsters 2 (USA), code FFFF0F:0001: scrambled
# graphics, and "down" changed 5 dots in a box of 114 by 22. The first version called that proven. The Incredible Hulk (USA, Europe),
# FF0826:FFFF: a real level select where "right" changes one digit, 14 dots in a box of 5 by 6.
MONSTERS = (png(9, size=(320, 224)),) * 2 + (png(9, size=(320, 224), spots=((15, 125), (40, 131), (77, 138), (101, 146), (128, 129))), png(9, size=(320, 224)))
HULK = (png(9, size=(320, 224)),) * 2 + (png(9, size=(320, 224), spots=[(136 + k % 5, 96 + k // 5) for k in (0, 1, 2, 3, 4, 7, 12, 17, 20, 22, 24, 26, 28, 29)]), png(9, size=(320, 224)))

class SwitchJobTest(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup); self.root = t.name; self.rom = self.root + '/Game.md'; self.played = []
        with open(self.rom, 'wb') as f: f.write(b'not a game')
        self.opens = lambda code, n: code == 'FF7E26:0001'; self.percent = 40.0; self.needs = ''; self.menu = {'down': MENU, 'right': STILL}; self.answers = False; R = self.root + '/research'
        def experiment(work, name, script, system, cheats=(), **k):
            self.played.append((name, script, cheats[0])); menu = self.opens(cheats[0], len(self.played)) and self.needs in script
            if name.startswith('place'):
                with open(f'{work}/shots/{name}-test1.png', 'wb') as f: f.write(name.encode() if self.answers else b'same')
                return {'checkpoints': []}
            if name.startswith('menu'):
                for i, seen in enumerate(self.menu[name.rsplit('-', 1)[1]]):
                    with open(f'{work}/shots/{name}-test{i}.png', 'wb') as f: f.write(seen)
                return {'checkpoints': []}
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

    def test_a_logo_or_a_story_scene_is_not_a_menu_and_not_proven(self):
        for seen in (STILL, tuple(png(n) for n in range(4)), (png(9), png(9), png(9, 80), png(9, 80))):
            self.menu = {'down': seen, 'right': seen}; d = self.start(again=True); f = d['findings'][0]
            self.assertEqual((f['proof'], d['outcome']), ('experimental', 'inconclusive')); self.assertIn('upset', f['verification']); self.assertTrue(f['picture'])

    def test_the_scrambled_graphics_of_king_of_the_monsters_2_are_never_proven(self):
        self.menu = {'down': MONSTERS, 'right': MONSTERS}; d = self.start(); f = d['findings'][0]
        self.assertEqual((f['proof'], d['outcome'], f['kind']), ('experimental', 'inconclusive', 'place'))

    def test_a_menu_where_only_a_digit_changes_is_a_menu(self):
        self.menu = {'down': STILL, 'right': HULK}; d = self.start(); self.assertEqual((d['outcome'], d['findings'][0]['kind']), ('found_proven', 'menu'))

    def test_a_menu_without_two_wrong_addresses_is_not_proven(self):
        for wrong, outcome in (((), 'inconclusive'), ((0x10,), 'inconclusive')):
            with mock.patch.object(S, 'WRONG', wrong): d = self.start(again=True)
            f = d['findings'][0]; self.assertEqual((f['proof'], d['outcome'], f['kind'], f['criteria']['negative_controls']['met']), ('experimental', outcome, 'menu', False))

    def test_a_menu_found_when_the_time_is_used_up_is_not_proven(self):
        clock = [0.0]; real = J.experiment
        def slow(work, name, *a, **k):
            if name.startswith('again'): clock[0] = 9999.0   # used up after the menu was seen, before the first wrong address
            return real(work, name, *a, **k)
        with mock.patch.object(J, 'experiment', slow), mock.patch.object(S.time, 'time', lambda: clock[0]): d = self.start()
        f = d['findings'][0]; self.assertEqual((f['proof'], d['state'], d['outcome']), ('experimental', 'stopped', 'budget_used')); self.assertFalse([n for n, _, _ in self.played if n.startswith('wrong')])

    def test_a_damaged_picture_is_told_plainly(self):
        whole = png(9)
        for broken in (b'', whole[:20], whole[:60]):
            self.menu = {'down': (broken, broken, whole, broken), 'right': STILL}; d = self.start(again=True)
            self.assertEqual((d['state'], d['failure_kind']), ('failed', 'storage')); self.assertIn('cannot be read', d['reason'])

    def test_a_hidden_place_stays_experimental_and_says_whether_the_game_answers(self):
        self.menu = {'down': STILL, 'right': STILL}
        for self.answers, said in ((True, 'The game answers the buttons'), (False, 'The game does not answer')):
            f = self.start(again=True)['findings'][0]; self.assertEqual((f['proof'], f['kind']), ('experimental', 'place')); self.assertIn(said, f['verification'])

    def test_a_code_that_keeps_a_number_is_not_judged_by_a_screen(self):
        for title, number in (('Infinite Lives', True), ('Freeze Time', True), ('Level Select', False), ('10 Lives + Level Select Enabled', False)):
            self.assertEqual(bool(S.COUNTED.search(title)), number, title)
        d = self.start(entry={'id': 'n', 'title': 'Infinite Lives', 'code': 'FF7E26:0001'}); self.assertEqual((d['outcome'], d['findings'], self.played), ('inconclusive', [], []))
        self.assertIn('value search', d['reason'])

    def test_presses_named_in_the_entry_are_tried_first_and_kept(self):
        self.assertIn('down+a+c*60', S.instructed('Enabled Cheat Code Level Select In Pause Press Down+A+C')[0])
        self.assertIn(' a*20', S.instructed('Press A on Title Screen for Debug Menu')[0]); self.assertIn('a+c*60', S.instructed('in pause, press and hold A + C until you see a choice')[0])
        self.assertEqual((S.instructed('Level Select'), S.instructed('Press Start On Start Game')), ([], []))
        self.needs = ' a*20'; d = self.start(entry={'id': 'x', 'title': 'Press A For Level Select', 'code': 'FF7E26:0001'}); f = d['findings'][0]
        self.assertEqual(d['outcome'], 'found_proven'); self.assertIn('a*20', f['activation']['presses'])
        with open(f"{self.root}/research/jobs/{d['job_key']}/{f['evidence']}") as e: kept = json.load(e)
        self.assertEqual((kept['presses_from'], kept['game'], kept['game_sha1']), ('the entry', 'Game.md', d['game_sha1']))

    def test_a_menu_that_goes_sideways_is_a_menu_too(self):
        self.menu = {'down': STILL, 'right': MENU}; self.assertEqual(self.start()['outcome'], 'found_proven')

    def test_pictures_are_read_right_with_every_row_filter(self):
        for how in range(5):
            for n, lit in enumerate((0, 77)):
                with open(f'{self.root}/{n}.png', 'wb') as f: f.write(png(9, lit, how))
            self.assertEqual(S.changed(self.root + '/0.png', self.root + '/1.png')[0], 77)

    def test_the_presses_stop_where_the_screen_was_seen(self):
        self.assertEqual([S.up_to('w9 shot a w5 shot start w3', k) for k in (0, 1, 2)], ['w9', 'w9 shot a w5', 'w9 shot a w5 shot start w3'])

    def test_a_small_difference_or_none_is_inconclusive_and_says_nothing_against_the_code(self):
        self.percent = 1.5; d = self.start(); self.assertEqual((d['outcome'], d['findings'], len(self.played)), ('inconclusive', [], len(S.SCRIPTS))); self.assertIn('nothing against the code', d['reason'])

    def test_later_button_presses_are_tried_when_the_first_show_nothing(self):
        self.needs = 'a+c*90'; self.assertEqual(self.start()['outcome'], 'found_proven')

    def test_a_screen_that_does_not_come_again_proves_nothing(self):
        self.opens = lambda code, n: n == 1; d = self.start(); self.assertEqual((d['outcome'], d['findings']), ('inconclusive', [])); self.assertIn('not the same one again', d['reason'])

    def test_a_wrong_address_that_leads_to_the_same_screen_proves_nothing(self):
        self.opens = lambda code, n: True; d = self.start(); self.assertEqual((d['outcome'], d['findings']), ('inconclusive', [])); self.assertIn('FF7E36', d['reason'])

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
        self.assertEqual((S.moved('FF0001:0018', -0x10), S.moved('FF0001:0018', 0x10), S.moved('FFFFFB:01', 0x10)), (None, 'FF0011:0018', None)); self.assertEqual(S.moved('7E00A204', 0x10), '7E00B204')
        with self.assertRaises(SystemExit): self.start(entry={'id': '../x', 'title': '', 'code': 'FF7E26:0001'})
        for code in ('ABCD-EFGH', 'FF0001:1+FF0002:1', '00FF12:01'):
            with self.assertRaises(SystemExit): self.start(entry={'id': 'x', 'title': '', 'code': code})

if __name__ == '__main__': unittest.main()
