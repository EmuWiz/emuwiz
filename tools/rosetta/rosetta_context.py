#!/usr/bin/env python3
"""What a research job sends to its model at each step, and what happens when the model does not answer.

Sent again at every step: the instructions, the newest tool outputs in full and ONE line for each older output. The whole output is in a
file of the run (steps/step-<n>.txt) and the model gets it back with the tool `recall`. The engine's own conversation is not changed.
A request that fails for a passing reason (no answer, server busy or starting) is made again after growing pauses, while the job's time
lasts, and counted; anything else is raised at once. Nothing here starts, stops or chooses a model."""
import json, os, time, urllib.error

FULL = 2          # newest tool outputs that are always sent whole
STEP = 2          # older ones are shortened this many at a time, so the start of the conversation stays the same for the model's cache
SHORT = 300       # an output up to this long is never shortened
PICTURE_STEPS = 2 # a picture is sent for this many answers, then only mentioned
WAITS = (5, 15, 45, 90, 180)   # seconds before each new try; the last one is repeated while time is left
RECALL = {'type': 'function', 'function': {'name': 'recall', 'description': 'Show again the whole output of an earlier step whose output was shortened to one line.',
          'parameters': {'type': 'object', 'properties': {'step': {'type': 'integer'}}, 'required': ['step']}}}

class ModelGone(RuntimeError):
    """The model did not answer in the time the job had."""

def passing(ex):
    """Is this a fault that usually goes away by itself?"""
    if isinstance(ex, urllib.error.HTTPError): return ex.code in (408, 425, 429, 500, 502, 503, 504)
    return isinstance(ex, (urllib.error.URLError, ConnectionError, TimeoutError))   # a refused, cut or timed-out connection

class Talk:
    """Takes the place of the engine's ask(messages, tools)."""
    def __init__(s, ask, until, folder=lambda: None, pause=time.sleep, again=lambda count, wait, why: None, ready=lambda: None, step=lambda n: None):
        """until: clock time the job ends; folder(): the run's folder; again(...): told at every new try; ready(): called before it, e.g. to
        get the model's lease back; step(n): told before every step. again, ready and step may raise to end the job (the person pressed Stop)."""
        s._ask, s.until, s.folder, s.pause, s.again, s.ready, s.step = ask, until, folder, pause, again, ready, step
        s.retries, s.steps, s.sent, s.tokens = 0, 0, [], []
        s.saved = set()

    def _step_file(s, n):
        d = s.folder(); return d and f'{d}/steps/step-{n}.txt'

    def _keep(s, n, text):
        path = s._step_file(n)
        if not path or n in s.saved: return bool(path)
        try:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, 'w') as f: f.write(text)
        except OSError: return False   # not saved: then it is sent whole, never lost
        s.saved.add(n); return True

    def view(s, messages):
        """The messages to send. A new list; the given one is left as it is."""
        names = {c.get('id'): c['function'] for m in messages for c in m.get('tool_calls') or []}
        tools = [i for i, m in enumerate(messages) if m.get('role') == 'tool']
        old = max(0, len(tools) - FULL) // STEP * STEP
        short = {i: n for n, i in enumerate(tools[:old], 1)}
        answers_after = lambda i: sum(m.get('role') == 'assistant' for m in messages[i:])
        out = []
        for i, m in enumerate(messages):
            text = m.get('content')
            if i in short and isinstance(text, str) and len(text) > SHORT and s._keep(short[i], text):
                f = names.get(m.get('tool_call_id')) or {}; first = text.strip().splitlines()[0][:90]
                out.append({**m, 'content': f"[step {short[i]}: {f.get('name', 'tool')}, {len(text.splitlines())} lines, begins: {first} ... recall({short[i]}) shows all]"})
            elif isinstance(text, list) and answers_after(i) >= PICTURE_STEPS: out.append({**m, 'content': '(earlier screenshot not sent again)'})
            else: out.append(m)
        return out

    def _recalled(s, call):
        try:
            n = int(json.loads(call['function']['arguments'])['step'])
            if n not in s.saved: return 'there is no shortened step with that number'
            with open(s._step_file(n)) as f: return f.read()
        except Exception: return 'that step cannot be shown'

    def _answer(s, messages, tools):
        tries = 0
        while True:
            try: return s._ask(messages, tools)
            except Exception as ex:
                if not passing(ex): raise
                wait = WAITS[min(tries, len(WAITS) - 1)]; why = f'{type(ex).__name__}: {ex}'[:160]
                if time.time() + wait >= s.until: raise ModelGone(f'the model did not answer, after {tries + 1} tries ({why})') from None
                tries += 1; s.retries += 1; s.again(s.retries, wait, why); s.pause(wait); s.ready()

    def __call__(s, messages, tools):
        s.steps += 1; s.step(s.steps); view = s.view(messages); used = {'prompt_tokens': 0, 'completion_tokens': 0}
        for turn in range(3):   # an answer that only asks for earlier output is served here, at most twice in a step
            offer = tools + [RECALL] if s.saved and turn < 2 else tools
            s.sent.append(sum(len(json.dumps(m)) for m in view if not isinstance(m.get('content'), list)) + len(json.dumps(offer)))
            rsp = s._answer(view, offer); m = rsp['choices'][0]['message']; u = rsp.get('usage') or {}
            for k in used: used[k] += u.get(k) or 0
            calls = m.get('tool_calls') or []; back = [c for c in calls if c['function']['name'] == 'recall']
            if not back or turn == 2 or len(back) < len(calls):   # real work in the answer goes to the engine without the recall calls
                if back: m['tool_calls'] = [c for c in calls if c not in back]
                break
            view = view + [{'role': 'assistant', 'content': m.get('content') or '', 'tool_calls': back}] + \
                   [{'role': 'tool', 'tool_call_id': c.get('id', ''), 'content': s._recalled(c)} for c in back]
        rsp['usage'] = {**(rsp.get('usage') or {}), **used}; s.tokens.append(used['prompt_tokens'])
        return rsp

def earlier_work(root, runs):
    """Short text for a job that starts again: the experiments its earlier parts finished, so the model does not repeat them."""
    lines = []
    for run in runs[-3:]:
        try:
            with open(os.path.join(root, run, 'experiments.json')) as f: done = json.load(f)
        except (OSError, ValueError): continue
        for e in done.values():
            sp, cps = e.get('spec') or {}, (e.get('result') or {}).get('checkpoints') or []
            if not cps: continue
            what = '; '.join(f'{k} {json.dumps(sp[k])[:120]}' for k in ('rom_patches', 'ram_writes', 'cheats') if sp.get(k)) or 'no change, memory read'
            lines.append(f"- {str(sp.get('script'))[:80]} | {what} -> screens differ up to {max(c.get('screen_percent_different', 0) for c in cps)}%")
    return ('\n\nAN EARLIER PART OF THIS JOB ALREADY RAN THESE EXPERIMENTS; do not repeat them:\n' + '\n'.join(lines[-15:])) if lines else ''
