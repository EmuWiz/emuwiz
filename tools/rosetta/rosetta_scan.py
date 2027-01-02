#!/usr/bin/env python3
"""Narrowing of candidate memory addresses for the research engine, with no model in the loop.

The same comparisons as the Cheat Finder (core `cheat_finder::script::Compare`): same, changed, increased, decreased,
increased_by N, decreased_by N, exact N. A candidate set starts as every address of one saved memory image and is narrowed
against later images, as often as wanted. The set lives in a file beside the run, never in the model's conversation: the model
chooses the next experiment and gets back only how many candidates are left and the first few."""
import json, os

COMPARES = ('same', 'changed', 'increased', 'decreased', 'increased_by', 'decreased_by', 'exact')
SHOWN = 8   # candidates shown to the model; the whole set stays in the file

def _values(ram, size):
    if size not in (1, 2, 4): raise ValueError('size must be 1, 2 or 4')
    return {a: int.from_bytes(ram[a:a + size], 'big') for a in range(0, len(ram) - size + 1, size)}

def _keep(compare, old, new, n):
    if compare == 'same': return new == old
    if compare == 'changed': return new != old
    if compare == 'increased': return new > old
    if compare == 'decreased': return new < old
    if compare == 'increased_by': return new - old == n
    if compare == 'decreased_by': return old - new == n
    if compare == 'exact': return new == n
    raise ValueError('compare must be one of: ' + ', '.join(COMPARES))

def _save(path, doc):
    tmp = path + '.tmp'
    with open(tmp, 'w') as f: json.dump(doc, f)
    os.replace(tmp, path)

def start(path, ram, size=1, base=0, note=''):
    """A new candidate set: every address of this image (offset + base = the address the emulator uses). Returns the summary."""
    doc = {'size': size, 'base': base, 'steps': [{'compare': 'start', 'left': 0, 'note': note}], 'values': {str(a): v for a, v in _values(ram, size).items()}}
    doc['steps'][0]['left'] = len(doc['values']); _save(path, doc)
    return summary(doc)

def narrow(path, ram, compare, n=None, note=''):
    """Keeps the candidates for which this image compares to the last one as asked; remembers the new values. Returns the summary.
    An emptied set is kept as it is (with the step that emptied it), so the mistake can be seen; it is never quietly refilled."""
    with open(path) as f: doc = json.load(f)
    if compare in ('increased_by', 'decreased_by', 'exact') and not isinstance(n, int): raise ValueError(compare + ' needs a number')
    new = _values(ram, doc['size'])
    doc['values'] = {a: new[int(a)] for a, old in doc['values'].items() if int(a) in new and _keep(compare, old, new[int(a)], n)}
    doc['steps'].append({'compare': compare if n is None else f'{compare} {n}', 'left': len(doc['values']), 'note': note})
    _save(path, doc)
    return summary(doc)

def summary(doc):
    """What the model is told: the count, the path the count took, and the first few candidates with their current values."""
    first = sorted(doc['values'].items(), key=lambda kv: int(kv[0]))[:SHOWN]
    return {'left': len(doc['values']), 'steps': [f"{s['compare']}: {s['left']}" for s in doc['steps']],
            'candidates': [{'addr': f"{doc['base'] + int(a):06X}", 'value': v} for a, v in first]}
