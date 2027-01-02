#!/usr/bin/env python3
"""Checks of the research job record (rosetta_record.py). No model, no emulator, no network:  python3 -I tools/rosetta/test_rosetta_record.py"""
import json, os, sys, tempfile, unittest
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rosetta_record as JR

SHA = '1da4b3fc92a6572e70d748ebad346aeb291f89f3'

class RecordTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.dir = self.tmp.name
    def tearDown(self): self.tmp.cleanup()
    def rec(self, objective=None): return JR.Record(self.dir, SHA, {'objective': objective, 'game': 'G.md'})
    def on_disk(self, r): return json.load(open(r.path))

    def test_the_key_is_the_agreed_formula(self):
        import hashlib
        self.assertEqual(JR.job_key(SHA.upper(), None), hashlib.sha256(f'{SHA}|hidden_content|{JR.ENGINE_VERSION}'.encode()).hexdigest())
        self.assertEqual(JR.canonical({'kind': 'goal', 'goal_id': 'lives'}), 'goal:lives')
        self.assertEqual(JR.canonical({'kind': 'question', 'text': 'Is There A Level Select?'}), 'question:is there a level select?')
        self.assertEqual(JR.canonical({'kind': 'something new'}), 'hidden_content')
        self.assertNotEqual(JR.job_key(SHA, None), JR.job_key(SHA, {'kind': 'goal', 'goal_id': 'lives'}))
        self.assertNotEqual(JR.job_key(SHA, None), JR.job_key(SHA, None, engine='another'))

    def test_a_record_is_written_where_the_page_looks_and_follows_the_states(self):
        r = self.rec(); r.begin()
        self.assertEqual(r.path, f'{self.dir}/jobs/{r.key}/job.json')
        self.assertEqual(self.on_disk(r)['state'], 'queued')
        r.set('waiting_for_resources'); r.set('running', lease='research-centre-1')
        d = self.on_disk(r)
        self.assertEqual((d['state'], d['lease'], d['job_key'], d['engine_version'], d['ended_at']), ('running', 'research-centre-1', r.key, JR.ENGINE_VERSION, None))
        self.assertTrue(d['started_at'].endswith('Z'))
        with self.assertRaises(AssertionError): r.set('finished somehow')

    def test_findings_are_experimental_and_nothing_but_a_passed_check_verifies_one(self):
        r = self.rec(); r.begin()
        r.add_findings('research/run-1', [{'title': 'Level select', 'status': 'screen change reproduced (meaning needs a human look at the picture)'},
                                          {'title': 'A lead', 'status': 'unverified lead'}])
        r.add_findings('research/run-1', [{'title': 'Level select again', 'status': 'x'}])   # the same run again adds nothing twice
        self.assertEqual([(f['id'], f['proof'], f['reproduced']) for f in r.doc['findings']],
                         [('research/run-1#1', 'experimental', True), ('research/run-1#2', 'experimental', False)])
        self.assertEqual(r.prove(lambda f: None), 0)
        self.assertEqual(r.prove(lambda f: 'yes'), 0)
        self.assertEqual(r.prove(lambda f: 1 / 0), 0)
        self.assertTrue(all(f['proof'] == 'experimental' for f in r.doc['findings']))
        self.assertEqual(r.prove(lambda f: f['id'].endswith('#1')), 1)
        self.assertEqual([f['proof'] for f in r.doc['findings']], ['proven_in_emulator', 'experimental'])

    def test_a_used_up_budget_with_nothing_verified_stops_and_is_not_tried_again(self):
        r = self.rec(); r.begin(); r.add_findings('run', [{'title': 'A lead', 'status': 'unverified lead'}])
        r.finish(seconds=12 * 60, minutes=12, proven=0)
        d = self.on_disk(r)
        self.assertEqual((d['state'], d['reason']), ('stopped', 'stopped: budget used, nothing verified'))
        self.assertTrue(d['ended_at'])
        again = self.rec()
        self.assertIn('already investigated', again.blocked_by(again.earlier()))

    def test_a_finished_look_is_kept_and_not_repeated_but_another_objective_is_a_new_job(self):
        r = self.rec(); r.begin(); r.finish(seconds=100, minutes=12, proven=0)
        self.assertEqual(self.on_disk(r)['state'], 'done')
        self.assertIn('nothing found', self.rec().blocked_by(self.rec().earlier()))
        other = self.rec({'kind': 'goal', 'goal_id': 'lives'})
        self.assertIsNone(other.earlier()); self.assertIsNone(other.blocked_by(None))

    def test_a_failed_stopped_or_cut_off_look_may_be_started_again_and_keeps_its_findings(self):
        for state, reason in (('failed', 'A game is running.'), ('stopped', 'stopped by you'), ('running', '')):
            r = self.rec(); r.begin(); r.add_findings('run', [{'title': 'Kept', 'status': 'unverified lead'}]); r.set(state, reason)
            again = self.rec(); before = again.earlier()
            self.assertIsNone(again.blocked_by(before), state)
            again.begin(before)
            self.assertEqual([f['title'] for f in self.on_disk(again)['findings']], ['Kept'])

    def test_a_record_that_cannot_be_read_is_never_taken_for_no_record(self):
        r = self.rec(); r.begin()
        open(r.path, 'w').write('{not json')
        self.assertEqual(self.rec().blocked_by(self.rec().earlier()), 'the earlier record cannot be read')
        json.dump({'job_key': 'f' * 64, 'state': 'done'}, open(r.path, 'w'))
        self.assertEqual(self.rec().earlier()['state'], 'unreadable')
        os.remove(r.path); os.symlink('/etc/hostname', r.path)
        self.assertEqual(self.rec().earlier()['state'], 'unreadable')

    def test_the_page_fields_tell_the_five_endings_apart_and_say_when_trying_again_makes_sense(self):
        def end(how):
            r = self.rec({'kind': 'goal', 'goal_id': how}); r.begin(); how_it_ends[how](r); d = self.on_disk(r)
            return d['outcome'], d['failure_kind'], d['can_retry']
        how_it_ends = {'budget': lambda r: r.finish(12 * 60, 12, 0), 'nothing': lambda r: r.finish(60, 12, 0),
                       'found': lambda r: (r.add_findings('run', [{'title': 'a'}]), r.finish(60, 12, r.prove(lambda f: True))),
                       'model': lambda r: r.set('failed', 'the model did not answer', failure_kind='model'), 'odd': lambda r: r.set('failed', 'x', failure_kind='weather'),
                       'game': lambda r: r.set('paused', 'A game is running.', outcome='paused_for_game'), 'person': lambda r: r.set('stopped', 'stopped by you')}
        self.assertEqual(end('budget'), ('budget_used', None, False)); self.assertEqual(end('nothing'), ('nothing_found', None, False))
        self.assertEqual(end('found'), ('found_proven', None, False)); self.assertEqual(end('model'), ('failed', 'model', True))
        self.assertEqual(end('odd'), ('failed', 'other', True)); self.assertEqual(end('game'), ('paused_for_game', None, True))
        self.assertEqual(end('person'), (None, None, True))
        r = self.rec(); r.begin()
        self.assertEqual((self.on_disk(r)['outcome'], self.on_disk(r)['can_retry']), (None, False))   # still going: nothing to retry

    def test_progress_and_candidates_are_written_at_every_step_and_survive_a_restart(self):
        r = JR.Record(self.dir, SHA, {'budget': {'minutes_per_game': 15}}); r.begin()
        r.progress('Comparing memory before and after a lost life', candidates_left=7)
        r.candidate('FFD01B', 'fell by one when a life was lost'); r.candidate('FFFE12', 'fell by one when a life was lost')
        r.candidate('FFD01B', '', 'tested_no'); r.progress('Testing address 2 of 2', candidates_left=1)
        d = self.on_disk(r)   # what a restart finds if the job is killed here
        self.assertEqual((d['progress']['step'], d['progress']['candidates_left'], d['progress']['minutes_budget']), ('Testing address 2 of 2', 1, 15.0))
        self.assertEqual([(c['address'], c['state']) for c in d['candidates']], [('FFD01B', 'tested_no'), ('FFFE12', 'untested')])
        again = JR.Record(self.dir, SHA, {'budget': {'minutes_per_game': 15}}); before = again.earlier()
        self.assertEqual(before['state'], 'queued'); self.assertIsNone(again.blocked_by(before))
        again.begin(before)
        self.assertEqual([c['address'] for c in again.doc['candidates'] if c['state'] == 'untested'], ['FFFE12'])

    def test_verified_results_end_as_done_with_their_count(self):
        r = self.rec(); r.begin(); r.add_findings('run', [{'title': 'a'}, {'title': 'b'}])
        r.finish(seconds=12 * 60, minutes=12, proven=r.prove(lambda f: f['id'] == 'run#2'))
        self.assertEqual((r.doc['state'], r.doc['reason']), ('done', '1 proven in the emulator, 1 experimental'))

    def test_only_this_computer_and_the_private_network_count_as_local(self):
        for url in ('http://127.0.0.1:8080/v1', 'http://172.19.0.1:18140/v1', 'http://192.168.1.51:1234', 'http://localhost:11434/v1', 'http://nobara:8080', 'http://box.local/v1'):
            self.assertTrue(JR.is_local(url), url)
        for url in ('https://api.example.com/v1', 'http://8.8.8.8/v1', '', None, 'not a url', 'https://models.example.org'):
            self.assertFalse(JR.is_local(url), url)

class RunnerTest(unittest.TestCase):
    """The job runner end to end, with stand-ins for the private research engine (not in this repository) and for the model."""
    def setUp(self):
        import types, hashlib, glob
        self.tmp = tempfile.TemporaryDirectory(); root = self.root = self.tmp.name
        os.makedirs(root + '/games'); os.makedirs(root + '/research')
        with open(root + '/games/G.md', 'wb') as f: f.write(b'game')
        self.sha = hashlib.sha1(b'game').hexdigest(); self.seconds = 60; self.found = []; self.ran = 0; test = self
        rr = types.ModuleType('rosetta_research'); rr.DIR = root + '/research'; rr.os = os; rr.glob = glob
        rr.STOP, rr.LOCK, rr.PIDF = (rr.DIR + '/' + n for n in ('STOP', 'lock', 'pid'))
        class Stop(Exception): pass
        rr.Stop = Stop; rr.now = lambda t: None; rr.mark = lambda job, **k: None; rr.published_md = lambda: {}; rr.slug = lambda s: s
        lr = types.ModuleType('local_researcher'); lr.ROOT = root; lr.hashlib = hashlib; lr.stem = lambda f: os.path.splitext(os.path.basename(f))[0]
        lr.set_provider = lambda p: None; lr.start_model = lambda: None
        def investigate(fname, minutes, max_turns, known, system):
            test.ran += 1; test.known = known; test.minutes = minutes; out = lr.Game(fname, system).out[len(root) + 1:]
            with open(f'{root}/{out}/recipes.json', 'w') as f: json.dump([dict(x, revision_sha1=test.sha, description='') for x in test.found], f)
            return {'file': fname, 'out': out, 'seconds': test.seconds, 'findings': len(test.found), 'reproduced': 0, 'model': 'm'}
        lr.investigate = investigate; lr.gate = lambda: 0; lr.ask = lambda messages, tools: {'choices': [{'message': {}}], 'usage': {'prompt_tokens': 100}}
        class Game:
            def __init__(s, fname, system): s.out = f'{root}/research/run-{test.ran}'; os.makedirs(s.out)
        lr.Game = Game; self.lr = lr
        pv = types.ModuleType('rosetta_providers'); self.prov = {'base_url': 'http://127.0.0.1:1/v1', 'minutes_per_game': 12, 'max_turns': 5, 'tools_ok': True}
        pv.get = lambda name: self.prov; pv.redact = lambda e, p: str(e)
        rs = types.ModuleType('rosetta_systems'); rs.PROFILES = {'megadrive': {'name': 'Mega Drive'}}
        rs.profile = lambda s: {'games_dir': root + '/games', 'exts': ('.md',)}; rs.game_path = lambda d, g: g if os.path.isabs(g) else os.path.join(d, g)
        self.stubs = {'rosetta_research': rr, 'local_researcher': lr, 'rosetta_providers': pv, 'rosetta_systems': rs}
        self.kept = {n: sys.modules.get(n) for n in list(self.stubs) + ['rosetta_job']}
        sys.modules.update(self.stubs); sys.modules.pop('rosetta_job', None)
        os.environ['BB_CONTROLLER'] = root + '/no-controller'
        import rosetta_job; self.job = rosetta_job

    def tearDown(self):
        for n, m in self.kept.items():
            sys.modules.pop(n, None)
            if m is not None: sys.modules[n] = m
        os.environ.pop('BB_CONTROLLER', None); self.tmp.cleanup()

    def run_job(self, **more):
        import io, contextlib
        path = self.root + '/job.json'
        with open(path, 'w') as f: json.dump(dict({'system': 'megadrive', 'mode': 'independent', 'profiles': ['p'], 'games': ['G.md']}, **more), f)
        out = io.StringIO()
        with contextlib.redirect_stdout(out): self.job.main(path)
        return [json.loads(l[6:]) for l in out.getvalue().splitlines() if l.startswith('EVENT ')]

    def record(self, objective=None):
        return json.load(open(f"{self.root}/research/jobs/{JR.job_key(self.sha, objective)}/job.json"))

    def test_a_look_that_finds_leads_is_recorded_as_experimental_and_not_run_twice(self):
        self.found = [{'title': 'Level select', 'status': 'screen change reproduced (meaning needs a human look at the picture)'}]
        events = self.run_job()
        d = self.record()
        self.assertEqual((d['state'], d['findings'][0]['id'], d['findings'][0]['proof']), ('done', 'research/run-1#1', 'experimental'))
        self.assertIn('nothing proven', d['reason'])
        self.assertEqual([e['state'] for e in events if e['ev'] == 'record'], ['done'])
        events = self.run_job()
        self.assertEqual(self.ran, 1)
        self.assertIn('already investigated', [e for e in events if e['ev'] == 'skipped'][0]['text'])
        self.run_job(objective={'kind': 'goal', 'goal_id': 'lives', 'instruction': 'Find lives.'})   # another objective is another job
        self.assertEqual(self.ran, 2)
        self.assertEqual(self.record({'kind': 'goal', 'goal_id': 'lives'})['request']['objective']['goal_id'], 'lives')

    def test_a_cheat_whose_value_falls_without_it_and_holds_with_it_keeps_its_evidence_but_is_not_called_verified(self):
        def ram(name, side, values):
            for i, v in enumerate(values):
                with open(f'{self.root}/research/{name}-{side}{i}.ram', 'wb') as f: f.write(bytes(0xFF10) + bytes([v]) + bytes(0xEF))
        for name in ('e1', 'e1-again', 'e2', 'e2-again'): ram(name, 'control', [3, 2]); ram(name, 'test', [3, 3] if name.startswith('e1') else [3, 2])
        watch = {'watch': {'addr': 0xFFFF10, 'size': 1}}
        self.found = [{'title': 'Infinite lives', 'status': 'unverified lead', 'recipe': watch, 'verify_runs': ['research/e1', 'research/e1-again'], 'verify_alive': [True, True], 'verify_same_start': [True, True]},
                      {'title': 'Lives that still fall', 'status': 'unverified lead', 'recipe': watch, 'verify_runs': ['research/e2', 'research/e2-again'], 'verify_alive': [True, True], 'verify_same_start': [True, True]},
                      {'title': 'Writes elsewhere too', 'status': 'unverified lead', 'recipe': dict(watch, ram_writes=[{'addr': 0xFFFF10, 'value': 3}, {'addr': 0xFFFE10, 'value': 3}]),
                       'verify_runs': ['research/e1', 'research/e1-again'], 'verify_alive': [True, True], 'verify_same_start': [True, True]},
                      {'title': 'No screen comparison', 'status': 'unverified lead', 'recipe': watch, 'verify_runs': ['research/e1', 'research/e1-again']},
                      {'title': 'A debug menu', 'status': 'unverified lead', 'recipe': {'verify_kind': 'screen_reached'}, 'verify_runs': ['research/e1', 'research/e1-again']},
                      {'title': 'Tried once', 'status': 'unverified lead', 'recipe': watch, 'verify_runs': ['research/e1']},
                      {'title': 'A screen change', 'status': 'screen change reproduced (meaning needs a human look at the picture)', 'recipe': {}}]
        self.run_job(objective={'kind': 'goal', 'goal_id': 'lives'})
        d = self.record({'kind': 'goal', 'goal_id': 'lives'})
        self.assertEqual([f['proof'] for f in d['findings']], ['experimental'] * 7)
        self.assertEqual((d['state'], d['reason']), ('done', 'finished within the budget: 7 experimental finding(s), nothing proven'))
        self.assertIn('does not show that the game uses this value', d['findings'][0]['verification'])
        kept = json.load(open(f"{self.root}/research/jobs/{d['job_key']}/{d['findings'][0]['evidence']}"))
        self.assertEqual((kept['passed'], kept['runs'][0]), (True, {'control': [3, 2], 'test': [3, 3]}))
        self.assertIn('still fell', d['findings'][1]['verification'])
        self.assertIn('writes somewhere other', d['findings'][2]['verification'])
        self.assertEqual((d['findings'][0]['kind'], d['findings'][4]['kind']), ('value_holds', 'screen_reached'))
        self.assertIn('cannot be verified automatically yet', d['findings'][4]['verification'])

    def test_a_verified_from_the_older_check_is_read_as_experimental_and_looked_at_again(self):
        self.run_job()
        path = f"{self.root}/research/jobs/{JR.job_key(self.sha, None)}/job.json"
        d = self.record(); d.update(state='done', reason='1 verified, 0 experimental', findings=[{'id': 'old#1', 'title': 'Old', 'proof': 'verified', 'check_version': 9}])
        with open(path, 'w') as f: json.dump(d, f)
        self.run_job()
        self.assertEqual(self.ran, 2)
        self.assertEqual([(f['id'], f['proof']) for f in self.record()['findings'] if f['id'] == 'old#1'], [('old#1', 'experimental')])

    def test_a_model_that_stops_answering_is_a_model_failure_that_loses_nothing_and_goes_on_later(self):
        whole, self.found = self.lr.investigate, [{'title': 'Seen before the cut', 'status': 'unverified lead'}]
        def cut(fname, minutes, max_turns, known, system):
            whole(fname, minutes, max_turns, known, system)
            with open(f'{self.root}/research/run-1/experiments.json', 'w') as f:
                json.dump({'exp01': {'spec': {'script': 'start w600 shot'}, 'result': {'checkpoints': [{'screen_percent_different': 2.0}]}}}, f)
            def dead(messages, tools): raise ConnectionRefusedError('no model')
            self.job.R.ask._ask = dead; self.job.R.ask.pause = lambda s: None; self.job.R.ask.until = self.job.time.time() + 30
            self.job.R.ask([{'role': 'user', 'content': 'x'}], [])
        self.lr.investigate = cut
        from unittest import mock
        with mock.patch.object(self.job.C, 'WAITS', (10, 1000)): self.run_job()
        d = self.record()
        self.assertEqual((d['state'], d['failure_kind'], d['can_retry'], d['retries'], d['runs']), ('failed', 'model', True, 1, ['research/run-1']))
        self.assertEqual([f['title'] for f in d['findings']], ['Seen before the cut'])
        self.assertIn('did not answer, after 2 tries', d['reason']); self.assertIs(self.lr.ask, self.job.R.ask); self.assertNotIsInstance(self.lr.ask, self.job.C.Talk)
        self.lr.investigate, self.found = whole, []; self.run_job(); d = self.record()
        self.assertIn('start w600 shot', self.known); self.assertEqual((d['state'], d['runs'], len(d['findings'])), ('done', ['research/run-1', 'research/run-2'], 1))

    def test_a_cut_off_job_keeps_its_used_minutes(self):
        self.run_job(); path = f"{self.root}/research/jobs/{JR.job_key(self.sha, None)}/job.json"
        d = self.record(); d.update(state='running', progress={'minutes_used': 5})
        with open(path, 'w') as f: json.dump(d, f)
        self.run_job(); self.assertEqual(self.minutes, 7)
        d = self.record(); d.update(state='running', progress={'minutes_used': 11.5})
        with open(path, 'w') as f: json.dump(d, f)
        self.run_job(); self.assertEqual((self.ran, self.record()['reason']), (2, JR.BUDGET_USED))

    def test_only_all_four_requirements_make_a_finding_verified(self):
        r = JR.Record(self.root, 'a' * 40, {}); whole = lambda: {n: {'met': True, 'text': 'seen', 'sha1': 'a' * 40} for n in JR.CRITERIA}
        f = lambda c, **k: {'id': 'x', 'proof': JR.PROVEN, 'check_version': JR.CHECK_VERSION, 'evidence': 'v.json', 'criteria': c, **k}
        good = f(whole()); self.assertEqual((r.promote(good), good['proof'], good['method']), ([], 'verified', JR.METHOD))
        for n in JR.CRITERIA:
            for c in ({**whole(), n: {'met': False, 'text': 'seen'}}, {**whole(), n: {'met': True, 'text': ' '}}, {k: v for k, v in whole().items() if k != n}):
                x = f(c); self.assertEqual((r.promote(x), x['proof']), ([n], JR.PROVEN))
        other = whole(); other['game_version']['sha1'] = 'b' * 40
        for x in (f(other), f(whole(), proof=JR.EXPERIMENTAL), f(whole(), check_version=2), f(whole(), evidence=None), f({}, confirmed_by_owner='2027-01-02'), f({}, proof='verified')):
            r.promote(x); self.assertNotEqual(x['proof'], 'verified')

    def test_a_used_up_budget_stops_the_look_for_good(self):
        self.seconds = 5 * 60
        self.run_job(budget={'minutes_per_game': 5})
        self.assertEqual((self.record()['state'], self.record()['reason']), ('stopped', JR.BUDGET_USED))
        self.run_job(budget={'minutes_per_game': 5})
        self.assertEqual(self.ran, 1)

    def test_a_job_for_local_models_only_never_uses_an_outside_service(self):
        self.prov['base_url'] = 'https://api.example.com/v1'
        events = self.run_job()
        self.assertEqual((self.ran, self.record()['state']), (0, 'failed'))
        self.assertIn('local models only', [e for e in events if e['ev'] == 'error'][0]['text'])
        self.run_job(budget={'local_only': False})   # switched off on purpose, and a failed look may be started again
        self.assertEqual((self.ran, self.record()['state']), (1, 'done'))

    def test_a_crash_in_the_engine_is_recorded_as_failed_with_its_reason(self):
        def boom(*a, **k): raise RuntimeError('emulator did not start')
        self.stubs['local_researcher'].investigate = boom
        self.run_job()
        self.assertEqual(self.record()['state'], 'failed'); self.assertIn('emulator did not start', self.record()['reason'])

    def test_stop_is_recorded_as_stopped_by_you(self):
        rr = self.stubs['rosetta_research']
        def stop(*a, **k): raise rr.Stop()
        self.stubs['local_researcher'].investigate = stop
        events = self.run_job()
        self.assertEqual((self.record()['state'], self.record()['reason']), ('stopped', 'stopped by you'))
        self.assertIn('stopped', [e['ev'] for e in events])

if __name__ == '__main__': unittest.main()
