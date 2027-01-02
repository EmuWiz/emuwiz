#!/usr/bin/env python3
"""The permanent record of one research job: <collection>/research/jobs/<job_key>/job.json.

One record per exact game and objective. The key is the same formula as core `research_job::job_key`:
sha256("<full game sha1, lower case>|<objective canonical>|<engine version>"), lower-case hex. The Research Centre page looks a
record up by that key; this runner is the only writer. A record is never removed here: only the person removes one.

A finding in a record is 'experimental', 'proven_in_emulator' when a targeted check passed, or 'verified' when promote() found all four
requirements met. Nothing else in the tools may write 'verified':
that word is set only by promote(), and a proof comes only from an explicit pass of the emulator check."""
import datetime, hashlib, ipaddress, json, os
from urllib.parse import urlsplit

ENGINE_VERSION = '2'   # 2: values are searched by comparing memory, without a model (rosetta_value_job.py), so an earlier look that found nothing may be made again. part of the job key: raise it when the research engine changes enough that an old result should not block a new look
STATES = ('queued', 'waiting_for_resources', 'running', 'verifying', 'paused', 'done', 'stopped', 'failed')
BUDGET_USED = 'stopped: budget used, nothing verified'
# How a job ended, for the page, in five plain cases (and None while it runs or when the person stopped it):
OUTCOMES = ('paused_for_game', 'budget_used', 'nothing_found', 'inconclusive', 'failed', 'found_proven', 'found_verified')
FAILURES = ('model', 'emulator', 'game_file', 'storage', 'other')
EXPERIMENTAL, PROVEN, VERIFIED = 'experimental', 'proven_in_emulator', 'verified'
METHOD = 'write_once_counting'   # stored with every promotion, so it can be told apart from the verified cheats EmuWiz came with
CRITERIA = ('game_version', 'intended_effect', 'repeatability', 'negative_controls')
# PROVEN:   # proven: the game itself goes on counting from a number written there once, and the value stays when held
CHECK_VERSION = 3   # written beside every PROVEN; a lower or missing number is not believed (core research_job::TRUSTED_CHECK_VERSION)
OLD_CHECK = 'checked with an older test that could be wrong: these results count as experimental'

def canonical(objective):
    o = objective or {}
    if o.get('kind') == 'goal': return 'goal:' + str(o.get('goal_id') or '')
    if o.get('kind') == 'question': return 'question:' + str(o.get('text') or '').lower()
    return 'hidden_content'

def job_key(sha1, objective, engine=ENGINE_VERSION):
    return hashlib.sha256(f'{sha1.strip().lower()}|{canonical(objective)}|{engine}'.encode()).hexdigest()

def is_local(base_url):
    """True only for an address on this computer or this private network (a number, or a name without a public domain).
    Anything that cannot be told is not local: a job that allows local models only then does not use it."""
    try: host = (urlsplit(str(base_url or '')).hostname or '').lower()
    except ValueError: return False
    if not host: return False
    try:
        a = ipaddress.ip_address(host)
        return a.is_loopback or a.is_private
    except ValueError:
        return host == 'localhost' or '.' not in host or host.endswith(('.local', '.lan', '.home.arpa'))

def _now(): return datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')

class Record:
    def __init__(s, research_dir, sha1, request):
        s.key = job_key(sha1, request.get('objective'))
        s.dir = os.path.join(research_dir, 'jobs', s.key); s.path = s.dir + '/job.json'
        s.doc = {'job_key': s.key, 'engine_version': ENGINE_VERSION, 'game_sha1': sha1.lower(), 'request': request, 'state': 'queued',
                 'reason': '', 'lease': None, 'started_at': None, 'ended_at': None, 'findings': [],
                 'progress': None, 'outcome': None, 'failure_kind': None, 'candidates': [], 'can_retry': False}
        s.minutes = float((request.get('budget') or {}).get('minutes_per_game') or request.get('minutes') or 0); s._t0 = None

    def earlier(s):
        """The record already on disk, or None. A record that cannot be read is returned as {'state': 'unreadable'}: never as 'no record'."""
        if not os.path.lexists(s.path): return None
        try:
            if os.path.islink(s.path) or os.path.getsize(s.path) > 1 << 20: raise ValueError
            doc = json.load(open(s.path))
            if doc.get('job_key') != s.key: raise ValueError
            sure = lambda f: f.get('proof') in (PROVEN, VERIFIED) and int(f.get('check_version') or 0) >= CHECK_VERSION and bool(f.get('evidence')) and bool(f.get('verification'))
            old = [f for f in doc.get('findings') or [] if f.get('proof') != EXPERIMENTAL and not sure(f)]   # also every 'verified' of an older check
            for f in old: f['proof'] = EXPERIMENTAL; f.pop('check_version', None)
            for f in doc.get('findings') or []:
                if f.get('proof') == VERIFIED and s.missing(f): f['proof'] = PROVEN
            if old:   # may be looked at again, and what that check passed is tested again
                doc.update(state='stopped', reason=OLD_CHECK, outcome=None, can_retry=True)
                for c in doc.get('candidates') or []:
                    if c.get('state') == 'tested_yes': c['state'] = 'untested'
            return doc
        except Exception: return {'state': 'unreadable', 'reason': 'the earlier record cannot be read'}

    def blocked_by(s, earlier):
        """Why this investigation is not started again, or None. A finished look (with or without a result) and a look that used its
        budget are kept and not repeated. One that failed, was stopped by the person or was cut off may be started again."""
        if earlier is None: return None
        st, why = earlier.get('state'), str(earlier.get('reason') or '')
        if st == 'unreadable': return why
        if st == 'done': return 'already investigated: ' + (why or 'finished')
        if st == 'stopped' and why == BUDGET_USED: return 'already investigated: ' + why
        return None

    def begin(s, earlier=None):
        for kept in ('findings', 'candidates', 'runs', 'retries'):   # results, tested candidates and the folders of earlier runs are kept, never dropped by a new attempt
            if earlier and earlier.get(kept): s.doc[kept] = earlier[kept]
        s.doc['started_at'] = _now(); s._t0 = datetime.datetime.now(); s.set('queued')

    def set(s, state, reason='', lease=None, outcome=None, failure_kind=None):
        assert state in STATES, state
        assert outcome is None or outcome in OUTCOMES, outcome
        if state == 'failed': outcome, failure_kind = 'failed', failure_kind if failure_kind in FAILURES else 'other'
        s.doc.update(state=state, reason=reason, outcome=outcome, failure_kind=failure_kind if outcome == 'failed' else None)
        if lease is not None: s.doc['lease'] = lease
        ended = state in ('done', 'stopped', 'failed', 'paused')
        if ended: s.doc['ended_at'] = _now()
        s.doc['can_retry'] = ended and outcome not in ('budget_used', 'nothing_found', 'inconclusive', 'found_proven', 'found_verified')
        s._write()

    def already_used(s, minutes):
        """Minutes an interrupted earlier part of this same job has used: they count towards its budget."""
        if s._t0: s._t0 -= datetime.timedelta(minutes=minutes)

    def progress(s, step, candidates_left=None):
        """What the job is doing now, in one plain sentence, written at every step so the page and a restart see the same thing."""
        used = (datetime.datetime.now() - s._t0).total_seconds() / 60 if s._t0 else 0
        s.doc['progress'] = {'step': str(step)[:200], 'candidates_left': candidates_left, 'minutes_used': round(used, 1), 'minutes_budget': s.minutes, 'updated_at': _now()}
        s._write()

    def candidate(s, address, description, state='untested'):
        """One candidate address and how far it got (untested, tested_no, tested_yes); written at once, so a restart does not test it again."""
        assert state in ('untested', 'tested_no', 'tested_yes'), state
        for c in s.doc['candidates']:
            if c['address'] == address: c.update(description=description or c['description'], state=state); break
        else: s.doc['candidates'].append({'address': address, 'description': description, 'state': state})
        s._write()

    def _write(s):
        os.makedirs(s.dir, exist_ok=True)
        tmp = s.path + '.tmp'
        with open(tmp, 'w') as f: json.dump(s.doc, f, indent=1)
        os.replace(tmp, s.path)

    def add_findings(s, run_folder, findings):
        """Findings of one run, all experimental. The id is '<run folder>#<n>'; one already recorded is kept as it is."""
        have = {f['id'] for f in s.doc['findings']}
        for n, f in enumerate(findings, 1):
            fid = f'{run_folder}#{n}'
            if fid not in have:
                s.doc['findings'].append({'id': fid, 'title': str(f.get('title') or '')[:120], 'proof': 'experimental',
                                          'reproduced': str(f.get('status') or '').startswith('screen')})

    def prove(s, check):
        """`check(finding)` looks at the emulator's evidence for one finding and returns True only when it is proven there. Anything
        else (False, None, an error) leaves the finding experimental. Returns how many are proven."""
        passed = 0
        for f in s.doc['findings']:
            if f['proof'] in (PROVEN, VERIFIED): passed += 1; continue
            try: ok = check(f) is True
            except Exception: ok = False
            if ok: f['proof'] = PROVEN; f['check_version'] = CHECK_VERSION; passed += 1
        return passed

    def missing(s, finding):
        """The requirements for 'verified' that this finding does not meet: each needs met = True and a sentence of what was seen, and
        the game version must be this record's exact file."""
        have = finding.get('criteria') or {}
        ok = lambda n: (have.get(n) or {}).get('met') is True and bool(str((have.get(n) or {}).get('text') or '').strip())
        return [n for n in CRITERIA if not ok(n) or (n == 'game_version' and (have[n].get('sha1') or '').lower() != s.doc['game_sha1'])]

    def promote(s, finding):
        """The only place that writes 'verified'. Refuses, and returns what is missing, unless the finding is proven by the current check,
        its evidence is named and all four requirements are met. The person's own confirmation is neither needed nor looked at."""
        gaps = s.missing(finding)
        if finding.get('proof') not in (PROVEN, VERIFIED) or finding.get('check_version') != CHECK_VERSION or not finding.get('evidence'): gaps = ['proof', *gaps]
        if not gaps: finding['proof'] = VERIFIED; finding['method'] = METHOD
        elif finding.get('proof') == VERIFIED: finding['proof'] = PROVEN
        return gaps

    def finish(s, seconds, minutes, proven):
        """The final state of an investigation that ran to its end. Nothing proven within the budget = stopped, and not tried again."""
        n = len(s.doc['findings'])
        if proven: return s.set('done', f'{proven} proven in the emulator, {n - proven} experimental', outcome='found_proven')
        if seconds >= minutes * 60 - 30: return s.set('stopped', BUDGET_USED, outcome='budget_used')
        s.set('done', f'finished within the budget: {n} experimental finding(s), nothing proven' if n else 'finished within the budget: nothing found', outcome='nothing_found')

def confirm(research_dir, job_key, finding_id, confirmed):
    """The person's own word, by their click: the date is written beside the finding, or taken away. It never changes a proof."""
    if len(job_key) != 64 or any(c not in '0123456789abcdef' for c in job_key): raise ValueError('that is not an investigation')
    path = os.path.join(research_dir, 'jobs', job_key, 'job.json')
    if os.path.islink(path) or os.path.islink(os.path.dirname(path)): raise ValueError('the record is a link and is not changed')
    with open(path) as f: doc = json.load(f)
    found = [f for f in doc.get('findings') or [] if f.get('id') == finding_id]
    if doc.get('job_key') != job_key or len(found) != 1: raise ValueError('that finding is not in the record')
    if confirmed: found[0]['confirmed_by_owner'] = _now()[:10]
    else: found[0].pop('confirmed_by_owner', None)
    with open(path + '.tmp', 'w') as f: json.dump(doc, f, indent=1)
    os.replace(path + '.tmp', path)
    return found[0].get('confirmed_by_owner')
