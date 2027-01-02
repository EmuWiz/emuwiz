#!/usr/bin/env python3
"""Self-test for rosetta_bridge.py. Run: python3 -I tools/test_rosetta_bridge.py   (uses a throw-away collection, touches nothing real)."""
import json, os, shutil, subprocess, sys, tempfile, unittest
HERE = os.path.dirname(os.path.abspath(__file__))

class Bridge(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix='rosetta-bridge-test-')
        os.makedirs(self.root + '/tools')   # only the shippable bundle: the bridge must not need the private research engine
        for name in ('rosetta_bridge.py', 'rosetta_providers.py', 'rosetta_systems.py', 'rosetta_record.py'): shutil.copy(os.path.join(HERE, name), self.root + '/tools/' + name)
        self.jobs = self.root + '/research/centre/jobs'
        os.makedirs(self.jobs + '/J1')
        with open(self.jobs + '/J1/log.txt', 'w') as f:
            f.write('EVENT {"ev": "item", "i": 1, "total": 1, "game": "G.md", "profile": "p", "mode": "independent"}\nline two\nline three\n')
        with open(self.jobs + '/latest', 'w') as f: f.write('J1')
        self.env = {'PATH': os.environ['PATH'], 'HOME': self.root + '/home'}

    def tearDown(self): shutil.rmtree(self.root, ignore_errors=True)

    def call(self, *args):
        r = subprocess.run([sys.executable, '-I', self.root + '/tools/rosetta_bridge.py', *args], input='', capture_output=True, text=True, env=self.env)
        return json.loads(r.stdout.strip().splitlines()[-1])

    def test_status_from_offset_is_not_a_job_id(self):   # the live activity panel always passes --from N
        for n, want in ((0, ['line two', 'line three']), (2, ['line three']), (3, [])):
            d = self.call('job-status', '--from', str(n))
            self.assertEqual(d['job_id'], 'J1', f'--from {n} must follow the latest job, not a job called {n!r}')
            self.assertEqual(d['lines'], want)
            self.assertEqual(d['next_line'], 3)
        self.assertEqual(self.call('job-status', 'J1', '--from', '2')['lines'], ['line three'])   # an explicit id still works

    def test_status_reports_progress_from_events(self):
        d = self.call('job-status', '--from', '0')
        self.assertEqual(d['progress'], {'i': 1, 'total': 1, 'game': 'G.md', 'profile': 'p'})

    def test_version_is_reported(self):
        self.assertGreaterEqual(self.call('version')['bridge_version'], 3)

    def test_systems_come_from_the_profile_table_and_unsupported_ones_are_refused(self):
        systems = self.call('systems')['systems']
        self.assertTrue(systems['megadrive']['supported'] and systems['snes']['supported'])
        self.assertFalse(systems['nes']['supported']); self.assertTrue(systems['nes']['reason'])
        r = subprocess.run([sys.executable, '-I', self.root + '/tools/rosetta_bridge.py', 'job-start'], input='{"system": "nes", "games": [], "mode": "independent"}',
                           capture_output=True, text=True, env=self.env)
        self.assertIn('not supported yet', r.stdout)

class CapabilityRecording(unittest.TestCase):
    """A capability check on an edited, unsaved model or address must not mark the SAVED profile."""
    def setUp(self):
        self.home = tempfile.mkdtemp(prefix='rosetta-caps-test-')
        self.old_home = os.environ.get('HOME'); os.environ['HOME'] = self.home
        import importlib.util
        spec = importlib.util.spec_from_file_location('providers_under_test', HERE + '/rosetta_providers.py')
        self.P = importlib.util.module_from_spec(spec); spec.loader.exec_module(self.P)
        def chat(p, messages, tools=None, **kw):
            if tools: return {'choices': [{'message': {'tool_calls': [{'function': {'arguments': '{"a": 17, "b": 25}'}}]}}]}
            return {'choices': [{'message': {'content': 'ok'}}]}
        self.P.chat = chat
        self.P.save({'name': 'home', 'base_url': 'http://127.0.0.1:8080/v1', 'model': 'A'})

    def tearDown(self):
        if self.old_home is None: os.environ.pop('HOME', None)
        else: os.environ['HOME'] = self.old_home
        shutil.rmtree(self.home, ignore_errors=True)

    def draft(self, **kw): return {**self.P.get('home'), **kw}

    def test_a_draft_model_that_passes_does_not_mark_the_saved_model(self):
        caps = self.P.capabilities(self.draft(model='B'))
        self.assertTrue(caps['tool calling'][0])                       # the window still sees the draft's result
        self.assertIsNone(self.P.get('home')['tools_ok'])              # the saved model A is not marked tool-capable

    def test_a_draft_address_does_not_mark_the_saved_profile(self):
        self.P.capabilities(self.draft(base_url='http://127.0.0.1:9999/v1'))
        self.assertIsNone(self.P.get('home')['tools_ok'])

    def test_the_saved_model_and_address_are_recorded(self):
        self.P.capabilities(self.draft(base_url='http://127.0.0.1:8080/v1/'))   # a trailing slash is the same address
        self.assertTrue(self.P.get('home')['tools_ok'])

class GamePaths(unittest.TestCase):
    def test_an_absolute_game_path_needs_no_games_folder(self):
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import rosetta_systems as RS
        self.assertEqual(RS.game_path(None, '/lib/Comix Zone (USA).md'), '/lib/Comix Zone (USA).md')
        self.assertEqual(RS.game_path('/games', 'a.md'), '/games/a.md')

if __name__ == '__main__': unittest.main()
