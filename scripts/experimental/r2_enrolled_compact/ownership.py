"""Synthetic Contract E adapter. Ownership register only; original core does I/O.

SQLite is the durable ownership register, not a replacement transaction journal.
One stable flock serializes the small enrolled fixture scope. No production API.
"""
from pathlib import Path
import copy, fcntl, hashlib, json, os, select, sqlite3, stat, subprocess, sys, tempfile

HERE = Path(os.environ['EMUWIZ_ENROLLED_TEST_STATE']).resolve()
DRIVER = HERE / 'build/bin/legacy-driver'

class Refuse(Exception): pass

def canonical(value): return json.dumps(value, sort_keys=True, separators=(',', ':')).encode()
def digest(value): return hashlib.sha256(value).hexdigest()
def load(path): return json.loads(Path(path).read_bytes())
def ident(path):
    s = os.lstat(path)
    if stat.S_ISLNK(s.st_mode): raise Refuse('symlink refused')
    return [s.st_dev, s.st_ino]

def hook(point):
    if os.environ.get('E_PAUSE') != point: return
    out, gate = int(os.environ['E_READY']), int(os.environ['E_GO'])
    os.write(out, b'P')
    if not select.select([gate], [], [], 15)[0]: raise Refuse('bounded hook timeout')
    if os.read(gate, 1) != b'G': raise Refuse('cancelled at ' + point)

def fsync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try: os.fsync(fd)
    finally: os.close(fd)

def init(root, collections):
    root = Path(root); root.mkdir(mode=0o700)
    for sub in ['journals', 'handoffs']: (root/sub).mkdir(mode=0o700)
    for name in ['lock', 'owners.sqlite']:
        fd = os.open(root/name, os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600); os.fsync(fd); os.close(fd)
    c = sqlite3.connect(f'file:{root}/owners.sqlite?mode=rw', uri=True)
    c.executescript('''PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;
        CREATE TABLE records(id TEXT PRIMARY KEY, original BLOB NOT NULL,
          keys TEXT NOT NULL, phase TEXT NOT NULL, revision INTEGER NOT NULL,
          checkpoint TEXT, pending TEXT);
        CREATE TABLE claims(key TEXT PRIMARY KEY, owner TEXT NOT NULL REFERENCES records(id));''')
    c.commit(); c.close()
    config = {'root': str(root), 'root_id': ident(root), 'lock_id': ident(root/'lock'),
              'db_id': ident(root/'owners.sqlite'), 'collections': [{'path':str(Path(p)), 'id':ident(p)} for p in collections]}
    for collection in config['collections']:
        p = collection['path']
        if str(Path(p).resolve()) != p: raise Refuse('noncanonical collection')
    fd = os.open(root/'config.json', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'wb') as f: f.write(canonical(config)); f.flush(); os.fsync(f.fileno())
    fsync_dir(root)
    return config

def authority(tx):
    fixed = copy.deepcopy(tx); fixed.pop('state', None)
    for e in fixed['entries']:
        for key in ['state', 'preflight_passed', 'preflight_failures', 'failure_reason',
                    'applied_at_unix', 'rolled_back_at_unix']: e.pop(key, None)
    return fixed

class Guard:
    def __init__(self, config):
        self.config = load(config); self.root = Path(self.config['root']); self.fd = None; self.c = None
        try:
            if ident(self.root) != self.config['root_id']: raise Refuse('registry root changed')
            for collection in self.config['collections']:
                if ident(collection['path']) != collection['id']: raise Refuse('enrolled root changed')
            self.fd = os.open(self.root/'lock', os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC)
            if ident(self.root/'lock') != self.config['lock_id']: raise Refuse('stable lock replaced')
            m = os.fstat(self.fd)
            if [m.st_dev, m.st_ino] != self.config['lock_id'] or m.st_nlink != 1: raise Refuse('lock identity')
            try: fcntl.flock(self.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError: raise Refuse('enrolled operation busy')
            if ident(self.root/'owners.sqlite') != self.config['db_id']: raise Refuse('ownership store replaced')
            self.c = sqlite3.connect(f'file:{self.root}/owners.sqlite?mode=rw', uri=True, timeout=0)
            self.c.row_factory = sqlite3.Row
            self.c.execute('PRAGMA synchronous=FULL'); self.c.execute('PRAGMA foreign_keys=ON')
            if self.c.execute('PRAGMA quick_check').fetchone()[0] != 'ok': raise Refuse('corrupt ownership store')
        except BaseException:
            self.close(); raise
    def close(self):
        if self.c is not None: self.c.close(); self.c = None
        # No LOCK_UN: an owned core child inherits this description. Killing the
        # wrapper must not release serialization while that child can still mutate.
        if self.fd is not None: os.close(self.fd); self.fd = None
    def __enter__(self): return self
    def __exit__(self, *args): self.close()
    def commit(self, change, point):
        self.c.execute('BEGIN IMMEDIATE')
        try:
            change(); hook(point+'-before-commit'); self.c.commit(); hook(point+'-after-commit')
        except BaseException:
            if self.c.in_transaction: self.c.rollback()
            raise
    def row(self, txid):
        row = self.c.execute('SELECT * FROM records WHERE id=?', (txid,)).fetchone()
        if row is None: raise Refuse('no admitted transaction')
        return row
    def token(self, row):
        return {'id': row['id'], 'revision': row['revision'], 'checkpoint': row['checkpoint'],
                'authority': digest(row['original']), 'phase': row['phase']}
    def require_token(self, row, token):
        if token != self.token(row): raise Refuse('stale or cross-ID request')
    def keys(self, tx):
        keys = []
        if not 0 < len(tx['entries']) <= 8 or tx.get('created_directories'): raise Refuse('unsupported entry/cleanup count')
        for e in tx['entries']:
            if e['operation'] != {'kind': 'rename_move'} or e['identity']['kind'] != 'regular_file': raise Refuse('only regular RenameMove')
            if e['identity']['size_bytes'] > 1024*1024: raise Refuse('bounded synthetic file size')
            keys.append('object:'+json.dumps([e['identity']['dev'], e['identity']['ino']]))
            for field in ['source_path', 'destination_path']:
                p = Path(e[field]); parent = p.parent
                if not p.is_absolute() or str(parent.resolve(strict=True)) != str(parent): raise Refuse('noncanonical parent')
                if not any(parent.is_relative_to(Path(root['path'])) for root in self.config['collections']): raise Refuse('unenrolled path')
                keys.append('slot:'+json.dumps([*ident(parent), p.name]))
        if len(set(keys)) != len(keys): raise Refuse('overlapping entries inside one fixture')
        return sorted(keys)
    def bound(self, row):
        tx = json.loads(row['original'])
        if self.keys(tx) != json.loads(row['keys']): raise Refuse('directory/name binding changed')
        return tx
    def core(self, mode, tx):
        with tempfile.NamedTemporaryFile(dir=self.root/'handoffs', suffix='.json', delete=False) as f:
            f.write(canonical(tx)); path = f.name
        inherited = [self.fd]
        for name in ['E_READY', 'E_GO', 'EMUWIZ_OPTION_A_READY_FD', 'EMUWIZ_OPTION_A_GO_FD']:
            if name in os.environ: inherited.append(int(os.environ[name]))
        child_record = Path(os.environ['E_CHILD_PID']) if os.environ.get('E_CHILD_PID') else None
        if child_record and not child_record.is_relative_to(HERE/'fixtures'): raise Refuse('fixture PID path')
        p = subprocess.Popen([str(DRIVER), mode, str(self.root/'journals'), path],
            pass_fds=tuple(set(inherited)), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if mode != 'probe' and child_record:
            child_record.write_text(str(p.pid))
        try: out, err = p.communicate(timeout=20)
        except BaseException:
            p.kill(); p.communicate(timeout=3); raise
        if p.returncode: raise Refuse('core worker failed: '+err[-300:])
        if mode == 'write':
            if out.strip() != 'written': raise Refuse('unexpected write acknowledgement')
            return {'operation_success':True}
        return json.loads(out)
    def restored(self, original):
        for e, observed in zip(original['entries'], self.core('probe', original)['objects'], strict=True):
            if observed['source'] != e['identity'] or observed['destination'] is not None: raise Refuse('originals not verified restored')
    def admit(self, tx):
        txid = tx['transaction_id']
        if not txid or len(txid)>80 or any(c not in 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_' for c in txid): raise Refuse('fixture ID')
        if tx['state'] != 'planned' or any(e['state'] != 'planned' for e in tx['entries']): raise Refuse('fresh plan required')
        keys = self.keys(tx)
        self.restored(tx)
        if (self.root/'journals'/f'{txid}.json').exists(): raise Refuse('journal already exists')
        if self.c.execute('SELECT 1 FROM records WHERE id=?', (txid,)).fetchone(): raise Refuse('ID already registered or retired')
        if self.c.execute('SELECT COUNT(*) FROM records').fetchone()[0] >= 32: raise Refuse('bounded experiment register full')
        for key in keys:
            if self.c.execute('SELECT owner FROM claims WHERE key=?', (key,)).fetchone(): raise Refuse('owned object or name slot')
        def change():
            self.c.execute('INSERT INTO records(id,original,keys,phase,revision,checkpoint,pending) VALUES(?,?,?,?,?,?,?)', (txid, canonical(tx), json.dumps(keys), 'ADMITTED', 0, None, None))
            self.c.executemany('INSERT INTO claims VALUES(?,?)', [(key, txid) for key in keys])
        self.commit(change, 'admission')
        return {'ok': True, 'token': self.token(self.row(txid))}
    def journal(self, row, expected=True):
        path = self.root/'journals'/f'{row["id"]}.json'
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
        try:
            m = os.fstat(fd)
            if not stat.S_ISREG(m.st_mode) or m.st_nlink != 1 or m.st_size > 4*1024*1024: raise Refuse('unsupported journal object')
            data = os.read(fd, 4*1024*1024)
        finally: os.close(fd)
        if expected and digest(data) != row['checkpoint']: raise Refuse('journal differs from retained checkpoint')
        tx = json.loads(data)
        if authority(tx) != authority(json.loads(row['original'])): raise Refuse('journal operation differs from independent admitted receipt')
        return tx
    def checkpoint(self, txid, tx):
        row = self.row(txid)
        if authority(tx) != authority(self.bound(row)): raise Refuse('operation authority changed')
        path = self.root/'journals'/f'{txid}.json'
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
        try:
            data = os.read(fd, 4*1024*1024)
            if json.loads(data) != tx: raise Refuse('worker receipt does not match journal')
            os.fsync(fd)
        finally: os.close(fd)
        fsync_dir(path.parent)
        self.commit(lambda:self.c.execute('UPDATE records SET phase=?,revision=revision+1,checkpoint=?,pending=NULL WHERE id=?',
                    ('READY', digest(data), txid)), 'checkpoint')
    def execute(self, action, txid, token, incoming=None, confirmation=None):
        row = self.row(txid); self.require_token(row, token); original = self.bound(row)
        if row['phase'] == 'RELEASED': raise Refuse('retired transaction')
        if action == 'apply':
            if row['phase'] != 'ADMITTED': raise Refuse('Apply already started')
            tx = original; self.restored(original)
        elif action == 'recover':
            if row['phase'] != 'INFLIGHT' or confirmation != 'fixture-controller-approved' or incoming != original: raise Refuse('explicit independent fixture recovery approval required')
            tx = self.journal(row, expected=False)
        else:
            if row['phase'] != 'READY': raise Refuse('unresolved operation requires explicit recovery')
            tx = self.journal(row)
        if action == 'publish':
            if incoming != tx: raise Refuse('stale complete receipt')
            self.core('write', tx); self.checkpoint(txid, tx)
            return {'ok': True, 'token': self.token(self.row(txid))}
        if action in ['release', 'cancel']:
            raise Refuse('use explicit release route')
        if action not in ['apply', 'undo', 'recover', 'reconcile']: raise Refuse('unsupported action')
        self.commit(lambda:self.c.execute('UPDATE records SET phase=?,revision=revision+1,pending=? WHERE id=?',
                    ('INFLIGHT', action, txid)), 'intent')
        hook('before-core')
        mode = {'recover':'undo-confined', 'undo':'undo-confined'}.get(action, action)
        result = self.core(mode, tx)
        hook('after-core')
        now = self.journal(self.row(txid), expected=False)
        self.checkpoint(txid, now)
        success = result.get('operation_success', False)
        if action in ['undo', 'recover']:
            success = success and now['state']=='rolled_back' and all(e['state'] in ['rolled_back','planned','skipped'] for e in now['entries'])
            if success: self.restored(original)
        return {'ok': bool(success), 'state': now['state'], 'entry_states':[e['state'] for e in now['entries']],
                'token': self.token(self.row(txid)), 'core': result}
    def release(self, txid, token, cancel=False):
        row = self.row(txid); self.require_token(row, token); original = self.bound(row)
        if row['phase'] == 'RELEASED': raise Refuse('already retired')
        if cancel:
            if row['checkpoint'] is not None or row['phase'] not in ['ADMITTED','INFLIGHT'] or row['pending'] not in [None,'apply']: raise Refuse('started recovery cannot be cancelled away')
            if (self.root/'journals'/f'{txid}.json').exists(): raise Refuse('journal exists; cancellation cannot discard recovery')
        else:
            if row['phase'] != 'READY': raise Refuse('uncertain checkpoint cannot release')
            tx = self.journal(row)
            if tx['state']!='rolled_back' or any(e['state'] not in ['rolled_back','planned','skipped'] for e in tx['entries']): raise Refuse('Undo not verified complete')
        self.restored(original)
        def change():
            self.c.execute('DELETE FROM claims WHERE owner=?', (txid,))
            self.c.execute('UPDATE records SET phase=?,revision=revision+1,pending=NULL WHERE id=?', ('RELEASED', txid))
        self.commit(change, 'release')
        return {'ok': True, 'token': self.token(self.row(txid))}

def main():
    action, config = sys.argv[1:3]
    if action == 'init': print(json.dumps(init(config, sys.argv[3:]))); return
    request = load(sys.argv[3]) if len(sys.argv)>3 else {}
    with Guard(config) as guard:
        if action == 'admit': result = guard.admit(request)
        elif action == 'status':
            row = guard.row(request['id']); result = {'ok':True, 'token':guard.token(row),
                'claims':guard.c.execute('SELECT COUNT(*) FROM claims WHERE owner=?',(row['id'],)).fetchone()[0]}
        elif action in ['release', 'cancel']:
            result = guard.release(request['id'], request['token'], action=='cancel')
        else: result = guard.execute(action, request['id'], request['token'], request.get('receipt'), request.get('confirmation'))
    print(json.dumps(result))

if __name__ == '__main__':
    raise SystemExit('Test support library only; use compact_admission.py through the fixture runner')
