#!/usr/bin/env python3
"""Self-test for rosetta_lease.py with a stand-in controller. Run: python3 -I tools/rosetta/test_rosetta_lease.py   (starts no model, touches nothing real)."""
import json, os, stat, sys, tempfile, shutil, unittest
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import rosetta_lease as L

FAKE = '''#!/bin/sh
# a stand-in for bb-controller: writes every call to calls.txt and answers from answers/<command>
d=$(dirname "$0"); echo "$*" >> "$d/calls.txt"
[ -f "$d/answers/$1.out" ] && cat "$d/answers/$1.out"
[ -f "$d/answers/$1.rc" ] && exit "$(cat "$d/answers/$1.rc")"
exit 0
'''
INFO = {'state': 'off', 'reason': 'no demand', 'gaming': False, 'waiting_for_resources': False, 'base_url': 'http://172.19.0.1:18140/v1'}

class LeaseTest(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix='rosetta-lease-test-')
        os.makedirs(self.root + '/answers')
        self.ctl = self.root + '/bb-controller'
        with open(self.ctl, 'w') as f: f.write(FAKE)
        os.chmod(self.ctl, stat.S_IRWXU)
        os.environ['BB_CONTROLLER'] = self.ctl
        self.answer('info', INFO)

    def tearDown(self):
        os.environ.pop('BB_CONTROLLER', None); shutil.rmtree(self.root, ignore_errors=True)

    def answer(self, cmd, out, rc=0):
        with open(f'{self.root}/answers/{cmd}.out', 'w') as f: f.write(out if isinstance(out, str) else json.dumps(out))
        with open(f'{self.root}/answers/{cmd}.rc', 'w') as f: f.write(str(rc))

    def calls(self):
        try:
            with open(self.root + '/calls.txt') as f: return f.read().splitlines()
        except OSError: return []

    def test_only_the_controllers_own_address_is_big_brain(self):
        self.assertTrue(L.is_big_brain('http://172.19.0.1:18140/v1'))
        self.assertTrue(L.is_big_brain('http://172.19.0.1:18140'))
        for other in ('http://172.19.0.1:8080/v1', 'http://192.168.1.51:18140/v1', 'https://api.example.com/v1', '', None):
            self.assertFalse(L.is_big_brain(other), other)

    def test_a_ready_model_is_held_and_released_when_the_job_ends(self):
        self.answer('request', '{"state": "requested", "lease_minutes": 22}\n{"state": "ready", "base_url": "http://172.19.0.1:18140/v1"}')
        with L.Lease('research-1', 22) as lease:
            self.assertEqual(lease.wait(60), (True, 'http://172.19.0.1:18140/v1'))
            self.assertTrue(lease.held)
        self.assertFalse(lease.held)
        calls = self.calls()
        self.assertEqual(calls[0], 'request research-1 22 --wait 30 --json')
        self.assertEqual(calls[-1], 'release research-1')

    def test_a_crash_inside_the_job_still_releases(self):
        self.answer('request', '{"state": "ready", "base_url": "http://172.19.0.1:18140/v1"}')
        with self.assertRaises(RuntimeError):
            with L.Lease('research-2', 10) as lease:
                lease.wait(5); raise RuntimeError('the engine failed')
        self.assertEqual(self.calls()[-1], 'release research-2')

    def test_the_lease_is_renewed_while_the_job_runs(self):
        self.answer('request', '{"state": "ready", "base_url": "http://172.19.0.1:18140/v1"}')
        with L.Lease('research-3', 10, every=0.05) as lease:
            lease.wait(5)
            for _ in range(100):
                if 'renew research-3 10' in self.calls(): break
                __import__('time').sleep(0.05)
        self.assertIn('renew research-3 10', self.calls())

    def test_a_running_game_is_said_plainly_and_the_request_is_not_left_behind(self):
        self.answer('request', 'not ready after 1 s: a game is using the graphics card.', rc=75)
        self.answer('info', dict(INFO, state='off', gaming=True, gaming_reason='a game is using the graphics card', waiting_for_resources=True))
        heard = []
        with L.Lease('research-4', 10) as lease:
            ok, why = lease.wait(1, say=heard.append, step=1)
        self.assertFalse(ok)
        self.assertIn('A game is running', why); self.assertIn('goes on afterwards', why)
        self.assertTrue(heard and heard[0]['gaming'])
        self.assertEqual(self.calls()[-1], 'release research-4')

    def test_stop_ends_the_wait_at_once(self):
        self.answer('request', 'not ready', rc=75)
        with L.Lease('research-5', 10) as lease:
            self.assertEqual(lease.wait(3600, stopped=lambda: True, step=1), (False, 'stopped'))
        self.assertEqual(self.calls().count('release research-5'), 1)

    def test_no_controller_is_an_answer_not_a_crash(self):
        os.environ['BB_CONTROLLER'] = self.root + '/absent'
        self.assertIsNone(L.info())
        self.assertFalse(L.is_big_brain('http://172.19.0.1:18140/v1'))
        with L.Lease('research-6', 10) as lease:
            ok, why = lease.wait(5)
        self.assertFalse(ok); self.assertIn('not running', why)

    def test_the_lease_length_stays_inside_what_the_controller_allows(self):
        self.assertEqual(L.Lease('a', 1).minutes, 5)
        self.assertEqual(L.Lease('a', 9999).minutes, 360)

    def test_the_module_reads_no_key_and_no_gpu_figure(self):
        with open(os.path.join(HERE, 'rosetta_lease.py')) as f: text = f.read()
        for word in ('api-key', 'nvidia-smi', 'key_file', 'open('): self.assertNotIn(word, text)

class JobTest(LeaseTest):
    """The job runner's use of the lease, with stand-ins for the private research engine (which is not in this repository)."""
    def setUp(self):
        super().setUp()
        import types, io, contextlib
        self.io, self.ctx = io, contextlib
        rr = types.ModuleType('rosetta_research'); rr.STOP = self.root + '/STOP'
        sys.modules['rosetta_research'] = rr; sys.modules['local_researcher'] = types.ModuleType('local_researcher')
        sys.modules.pop('rosetta_job', None)
        import rosetta_job
        self.job = rosetta_job; self.job.MODEL_WAIT = 1

    def tearDown(self):
        for name in ('rosetta_research', 'local_researcher', 'rosetta_job'): sys.modules.pop(name, None)
        super().tearDown()

    def run_it(self, lease, url):
        out = self.io.StringIO()
        with self.ctx.redirect_stdout(out): got = self.job.big_brain(lease, {'base_url': url}, 12, 'G.md', 'p')
        return got, [json.loads(l[6:]) for l in out.getvalue().splitlines() if l.startswith('EVENT ')]

    def test_another_provider_never_touches_the_controller_lease(self):
        (lease, why), events = self.run_it(None, 'http://192.0.2.7:8080/v1')
        self.assertEqual((lease, why, events), (None, None, []))
        self.assertEqual(self.calls(), ['info'])

    def test_big_brain_is_asked_once_for_the_whole_job_and_progress_is_reported(self):
        self.answer('request', '{"state": "ready", "base_url": "http://172.19.0.1:18140/v1"}')
        (lease, why), events = self.run_it(None, 'http://172.19.0.1:18140/v1')
        self.assertIsNone(why); self.assertTrue(lease.held)
        self.assertEqual([e['state'] for e in events], ['requested', 'ready'])
        self.assertEqual(self.calls()[1], f'request research-centre-{os.getpid()} 22 --wait 1 --json')
        (again, why), events = self.run_it(lease, 'http://172.19.0.1:18140/v1')   # the next game of the same job
        self.assertIs(again, lease); self.assertEqual(events, [])
        self.assertEqual(sum(c.startswith('request') for c in self.calls()), 1)
        lease.release()
        self.assertEqual(self.calls()[-1], f'release research-centre-{os.getpid()}')

    def test_with_the_lease_the_engine_asks_the_controller_and_not_the_graphics_card(self):
        self.answer('request', '{"state": "ready", "base_url": "http://172.19.0.1:18140/v1"}')
        engine = sys.modules['local_researcher']; engine.gpu_decision = lambda: ('pause', 'a game is using 36% of the GPU (strata)', 0)
        (lease, why), _ = self.run_it(None, 'http://172.19.0.1:18140/v1')
        self.assertEqual(engine.gpu_decision(0), ('go', '', 0))   # Big Brain's own model at work is not a game
        self.answer('info', dict(INFO, gaming=True, gaming_reason='a game is using the graphics card'))
        level, reason, _ = engine.gpu_decision(0)
        self.assertEqual(level, 'pause'); self.assertIn('A game is running', reason)
        lease.release()

    def test_another_provider_keeps_the_engines_own_reading(self):
        engine = sys.modules['local_researcher']; own = engine.gpu_decision = lambda: ('go', '', 0)
        self.run_it(None, 'http://192.0.2.7:8080/v1')
        self.assertIs(engine.gpu_decision, own)

    def test_a_game_in_the_way_is_reported_with_its_reason_and_the_job_item_is_not_run(self):
        self.answer('request', 'not ready', rc=75)
        self.answer('info', dict(INFO, gaming=True, gaming_reason='a game is using the graphics card', waiting_for_resources=True))
        (lease, why), events = self.run_it(None, 'http://172.19.0.1:18140/v1')
        self.assertIn('A game is running', why); self.assertFalse(lease.held)
        self.assertTrue(events[-1]['gaming'] and events[-1]['waiting'])

    def test_stop_while_waiting_is_a_stop_not_an_error(self):
        self.answer('request', 'not ready', rc=75)
        with open(self.root + '/STOP', 'w'): pass
        (lease, why), _ = self.run_it(None, 'http://172.19.0.1:18140/v1')
        self.assertEqual(why, 'stopped'); self.assertFalse(lease.held)

if __name__ == '__main__': unittest.main()
