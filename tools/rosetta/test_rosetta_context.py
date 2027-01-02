#!/usr/bin/env python3
"""Tests for what is sent to the model at each step and for new tries. No model, no network:  python3 -I tools/rosetta/test_rosetta_context.py"""
import json, os, sys, tempfile, time, unittest, urllib.error
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rosetta_context as C

def talk(n, size=2000):
    m = [{'role': 'system', 'content': 'instructions'}, {'role': 'user', 'content': 'the game'}]
    for i in range(1, n + 1):
        m.append({'role': 'assistant', 'content': '', 'tool_calls': [{'id': f'c{i}', 'function': {'name': 'disassemble', 'arguments': '{"offset":"%06X"}' % i}}]})
        m.append({'role': 'tool', 'tool_call_id': f'c{i}', 'content': f'output {i}\n' + 'x' * size})
    return m
def answer(calls=(), tokens=10): return {'choices': [{'message': {'content': '', 'tool_calls': list(calls)}}], 'usage': {'prompt_tokens': tokens, 'completion_tokens': 1}}
def recall(n): return {'id': 'r', 'function': {'name': 'recall', 'arguments': json.dumps({'step': n})}}
WORK = {'id': 'w', 'function': {'name': 'experiment', 'arguments': '{}'}}

class ContextTest(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup); self.dir = t.name; self.asked, self.answers, self.paused = [], [], []
    def make(self, seconds=900, **k):
        def ask(messages, tools):
            self.asked.append((messages, tools)); a = self.answers.pop(0) if self.answers else answer()
            if isinstance(a, Exception): raise a
            return a
        return C.Talk(ask, time.time() + seconds, lambda: self.dir, self.paused.append, **k)

    def test_older_output_is_one_line_and_kept_in_a_file_and_the_engines_messages_stay(self):
        m = talk(9); before = json.dumps(m); self.make()(m, [])
        out = [x['content'] for x in self.asked[0][0] if x['role'] == 'tool']
        self.assertEqual([len(x) > 1000 for x in out], [False] * 6 + [True] * 3)
        self.assertIn('[step 1: disassemble, 2 lines, begins: output 1', out[0])
        self.assertEqual(open(self.dir + '/steps/step-6.txt').read(), m[13]['content']); self.assertEqual(json.dumps(m), before)

    def test_the_beginning_stays_the_same_from_step_to_step(self):
        t = self.make(); a, b = t.view(talk(8)), t.view(talk(9))
        self.assertEqual(b[:len(a)], a)

    def test_output_that_cannot_be_saved_is_sent_whole(self):
        t = self.make(); t.folder = lambda: None
        self.assertTrue(all(len(x['content']) > 1000 for x in t.view(talk(9)) if x['role'] == 'tool'))

    def test_the_model_gets_an_earlier_output_back(self):
        self.answers = [answer([recall(2)]), answer([WORK])]; t = self.make(); r = t(talk(9), [])
        self.assertIn('output 2\nxxx', self.asked[1][0][-1]['content'])
        self.assertEqual(([c['id'] for c in r['choices'][0]['message']['tool_calls']], r['usage']['prompt_tokens']), (['w'], 20))

    def test_work_beside_a_recall_goes_on_and_endless_recalls_end(self):
        self.answers = [answer([recall(1), WORK])]
        self.assertEqual([c['id'] for c in self.make()(talk(9), [])['choices'][0]['message']['tool_calls']], ['w'])
        self.asked.clear(); self.answers = [answer([recall(1)])] * 9
        self.assertEqual(self.make()(talk(9), [])['choices'][0]['message']['tool_calls'], []); self.assertEqual(len(self.asked), 3)

    def test_a_picture_is_not_sent_again_and_again(self):
        m = talk(1) + [{'role': 'user', 'content': [{'type': 'image_url'}]}]; t = self.make()
        self.assertIsInstance(t.view(m)[-1]['content'], list)
        self.assertEqual(t.view(m + talk(2)[2:])[4]['content'], '(earlier screenshot not sent again)')

    def test_a_model_that_comes_back_is_asked_again_and_counted(self):
        told, ready = [], []
        self.answers = [urllib.error.URLError('refused'), urllib.error.HTTPError('u', 503, 'loading', {}, None), answer([WORK])]
        t = self.make(again=lambda *a: told.append(a), ready=lambda: ready.append(1)); t(talk(1), [])
        self.assertEqual((t.retries, self.paused, [x[0] for x in told], len(ready)), (2, [5, 15], [1, 2], 2))

    def test_new_tries_end_with_the_jobs_time_and_a_wrong_request_is_not_repeated(self):
        self.answers = [ConnectionResetError('cut')] * 5
        with self.assertRaises(C.ModelGone): self.make(seconds=10)(talk(1), [])
        self.assertEqual(self.paused, [5] * len(self.paused)); self.paused.clear()
        self.answers = [urllib.error.HTTPError('u', 400, 'bad', {}, None)]
        with self.assertRaises(urllib.error.HTTPError): self.make()(talk(1), [])
        self.assertEqual(self.paused, [])

    def test_earlier_experiments_are_told_to_a_job_that_starts_again(self):
        os.makedirs(self.dir + '/run')
        with open(self.dir + '/run/experiments.json', 'w') as f:
            json.dump({'exp01': {'spec': {'script': 'start w600 shot', 'ram_writes': [{'addr': 5, 'value': 3}]}, 'result': {'checkpoints': [{'screen_percent_different': 1.5}]}},
                       'exp02': {'spec': {'script': 'x'}, 'result': {'error': 'no'}}}, f)
        text = C.earlier_work(self.dir, ['gone', 'run'])
        self.assertIn('start w600 shot | ram_writes', text); self.assertIn('1.5%', text); self.assertEqual(text.count('\n- '), 1)
        self.assertEqual(C.earlier_work(self.dir, ['gone']), '')

if __name__ == '__main__': unittest.main()
