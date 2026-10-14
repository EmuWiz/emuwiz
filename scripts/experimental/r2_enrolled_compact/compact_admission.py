"""Test-only connection: existing Contract E register -> existing compact bridge."""
from pathlib import Path
import hashlib, json, os, sqlite3, subprocess, sys, tempfile
import ownership as e

DRIVER=e.HERE/'build/bin/compact-driver'

def create(root, collections, verifier):
    config=e.init(root,collections)
    c=sqlite3.connect(Path(root)/'owners.sqlite')
    c.execute('ALTER TABLE records ADD COLUMN compact_receipt BLOB');c.commit();c.close()
    config.update(verifier_path=str(verifier),verifier_sha=e.digest(Path(verifier).read_bytes()))
    path=Path(root)/'compact-config.json'
    fd=os.open(path,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
    with os.fdopen(fd,'wb') as f:f.write(e.canonical(config));f.flush();os.fsync(f.fileno())
    e.fsync_dir(root)
    return path

class CompactGuard(e.Guard):
    def invoke(self,mode,original,request):
        if mode not in ['initialize','inspect','verify-release']:
            verifier=Path(self.config['verifier_path'])
            if e.digest(verifier.read_bytes())!=self.config['verifier_sha']:raise e.Refuse('independent verifier configuration changed')
            request=dict(request,verifier_path=str(verifier))
        files=[]
        for value in [original,request]:
            with tempfile.NamedTemporaryFile(dir=self.root/'handoffs',suffix='.json',delete=False) as f:
                f.write(e.canonical(value));files.append(f.name)
        inherited=[self.fd]
        for name in ['E_READY','E_GO','EMUWIZ_OPTION_A_READY_FD','EMUWIZ_OPTION_A_GO_FD']:
            if name in os.environ:inherited.append(int(os.environ[name]))
        pid_file=Path(os.environ['E_CHILD_PID']) if os.environ.get('E_CHILD_PID') else None
        if pid_file and not pid_file.is_relative_to(e.HERE/'fixtures'):raise e.Refuse('fixture PID path')
        p=subprocess.Popen([str(DRIVER),mode,*files],pass_fds=tuple(set(inherited)),stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        if pid_file and mode not in ['inspect','verify-release']:pid_file.write_text(str(p.pid))
        try:out,err=p.communicate(timeout=25)
        except BaseException:p.kill();p.communicate(timeout=3);raise
        if p.returncode not in [0,2]:raise e.Refuse(f'compact worker terminated {p.returncode}; ownership retained')
        try:result=json.loads(out)
        except ValueError:raise e.Refuse('invalid compact worker result: '+err[-200:])
        if not result.get('ok'):raise e.Refuse(result.get('error','compact refusal'))
        # Preserve the complete result/diagnostics as test evidence. This file
        # is not independently trusted mutation authority.
        with tempfile.NamedTemporaryFile(dir=self.root/'handoffs',suffix='-result.json',delete=False) as f:
            f.write(e.canonical(result));f.flush();os.fsync(f.fileno())
        return result
    def saved(self,row):
        if row['compact_receipt'] is None:raise e.Refuse('compact initialization has no acknowledged receipt; preserve evidence')
        return json.loads(row['compact_receipt'])
    def inspect(self,row,expected=False):
        original=self.bound(row);saved=self.saved(row)
        result=self.invoke('inspect',original,{'ticket':saved['ticket']})['view']
        if expected and result['container_sha']!=row['checkpoint']:raise e.Refuse('compact evidence differs from retained checkpoint')
        return result
    def record(self,txid,result):
        row=self.row(txid);original=self.bound(row)
        if e.authority(result['receipt']['transaction'])!=e.authority(original):raise e.Refuse('complete compact receipt has foreign authority')
        actual=self.invoke('inspect',original,{'ticket':result['ticket']})['view']
        if actual['container_sha']!=result['container_sha'] or actual['committed_prefix']!=result['receipt']['prefix']:
            raise e.Refuse('complete compact receipt differs from actual store')
        self.commit(lambda:self.c.execute('UPDATE records SET phase=?,revision=revision+1,checkpoint=?,pending=NULL,compact_receipt=? WHERE id=?',
            ('READY',result['container_sha'],e.canonical(result),txid)),'checkpoint')
    def execute_compact(self,action,request):
        row=self.row(request['id']);self.require_token(row,request['token']);original=self.bound(row)
        if row['phase']=='RELEASED':raise e.Refuse('retired transaction')
        if action=='initialize':
            if row['phase']!='ADMITTED' or row['compact_receipt'] is not None:raise e.Refuse('compact initialization already started')
            self.restored(original);payload={};mode='initialize'
        else:
            if action=='recover':
                if row['phase']!='INFLIGHT':raise e.Refuse('no interrupted operation to recover')
            elif row['phase']!='READY':raise e.Refuse('explicit signed recovery required for unresolved operation')
            self.inspect(row,expected=action!='recover')
            mode={'recover':'undo'}.get(action,action)
            if mode not in ['apply','undo','verify-checkpoint']:raise e.Refuse('unsupported compact action')
            payload={k:request[k] for k in ['approval','receipt','crash_before_applied'] if k in request}
        self.commit(lambda:self.c.execute('UPDATE records SET phase=?,revision=revision+1,pending=? WHERE id=?',
            ('INFLIGHT',action,row['id'])),'intent')
        e.hook('before-core')
        result=self.invoke(mode,original,payload)
        e.hook('after-core')
        self.record(row['id'],result)
        success=result.get('operation_success',True)
        return {'ok':bool(success),'token':self.token(self.row(row['id'])),'compact':result}
    def release_compact(self,request):
        row=self.row(request['id']);self.require_token(row,request['token']);original=self.bound(row)
        if row['phase']!='READY':raise e.Refuse('unresolved ownership cannot release')
        saved=self.saved(row);tx=saved['receipt']['transaction']
        if tx['state']!='rolled_back' or any(x['state'] not in ['rolled_back','skipped'] for x in tx['entries']):raise e.Refuse('compact Undo not verified complete')
        self.inspect(row,expected=True)
        self.invoke('verify-release',original,{'ticket':saved['ticket']})
        self.restored(original)
        def change():
            self.c.execute('DELETE FROM claims WHERE owner=?',(row['id'],))
            self.c.execute('UPDATE records SET phase=?,revision=revision+1,pending=NULL WHERE id=?',('RELEASED',row['id']))
        self.commit(change,'release')
        return {'ok':True,'token':self.token(self.row(row['id']))}

def main():
    action,config,request_file=sys.argv[1:4];request=e.load(request_file)
    with CompactGuard(config) as g:
        if action=='admit':result=g.admit(request)
        elif action=='status':
            row=g.row(request['id']);result={'ok':True,'token':g.token(row),'claims':g.c.execute('SELECT COUNT(*) FROM claims WHERE owner=?',(row['id'],)).fetchone()[0],
                'compact':json.loads(row['compact_receipt']) if row['compact_receipt'] else None}
        elif action=='inspect':
            row=g.row(request['id']);result={'ok':True,'view':g.inspect(row)}
        elif action=='release':result=g.release_compact(request)
        else:result=g.execute_compact(action,request)
    print(json.dumps(result))

if __name__=='__main__':
    assert os.geteuid()!=0
    try:main()
    except (e.Refuse,OSError,ValueError,KeyError,sqlite3.Error) as error:
        print(json.dumps({'ok':False,'refused':str(error)}));sys.exit(2)
