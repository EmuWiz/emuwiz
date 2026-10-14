"""Bounded synthetic integration; actual bytes/inodes/store/receipts are asserted."""
from pathlib import Path
import copy, hashlib, json, os, select, signal, subprocess, sys, unittest
import compact_admission as adapter
import ownership as e

SRC=Path(__file__).resolve().parent
ROOT=Path(os.environ['EMUWIZ_ENROLLED_TEST_STATE']).resolve()
TAG=os.environ.get('E_RUN_TAG','initial')
FIXTURES=ROOT/'fixtures'/TAG;FIXTURES.mkdir(mode=0o700)
ENV=dict(os.environ,HOME=str(ROOT/'home'),XDG_CONFIG_HOME=str(ROOT/'config'),XDG_DATA_HOME=str(ROOT/'data'),XDG_CACHE_HOME=str(ROOT/'cache'),TMPDIR=str(ROOT/'tmp'),EMUWIZ_ENROLLED_TEST_STATE=str(ROOT))
for name in list(ENV):
    if name.startswith(('E_','EMUWIZ_OPTION_A_')) or name=='LD_PRELOAD':ENV.pop(name)
COUNTER=0;OBS=[]
def load(p):return json.loads(Path(p).read_bytes())
def file(c,value):
    global COUNTER
    COUNTER+=1;p=c/f'request-{COUNTER}.json';p.write_bytes(e.canonical(value));return p
def ticket(t,**extra):return dict(id=t['id'],token=t,**extra)
def invoke(args,env=None):
    p=subprocess.run(list(map(str,args)),env=env or ENV,capture_output=True,text=True,timeout=30)
    assert p.returncode in [0,2],(args,p.returncode,p.stdout,p.stderr)
    return json.loads(p.stdout)
def cmd(c,action,request):return invoke([sys.executable,'-B',SRC/'compact_admission.py',action,c/'registry/compact-config.json',file(c,request)])
def status(c,txid='a'):return cmd(c,'status',{'id':txid})
def issuer(c,mode,**request):
    return invoke([ROOT/'build/bin/compact-driver',mode,c/'approved.json',file(c,dict(issuer_directory=str(c/'issuer'),**request))])
def grant(c,action):
    v=issuer(c,'issue',action=action);assert v['ok'],v;return v['approval']
def prepare(c,txid,source,dest,root=None):
    p=c/f'approved-{txid}.json';root=root or c/'roms'
    result=subprocess.run([str(ROOT/'build/bin/legacy-driver'),'prepare',str(root),txid,source,dest,str(p)],env=ENV,capture_output=True,text=True,timeout=10)
    assert result.returncode==0,result.stderr
    return load(p)
def legacy(c,mode,tx):
    return invoke([ROOT/'build/bin/legacy-driver',mode,c/'legacy-journals',file(c,tx)])
def container(c):return c/'roms/emuwiz-synthetic-recovery-v2/container.v2'
def checkpoint(c):return hashlib.sha256(container(c).read_bytes()).hexdigest()
def pending(c,action,request,point):
    rr,rw=os.pipe();gr,gw=os.pipe()
    env=dict(ENV,LD_PRELOAD=str(ROOT/'build/bin/interposer.so'),EMUWIZ_OPTION_A_PAUSE=point,
        EMUWIZ_OPTION_A_READY_FD=str(rw),EMUWIZ_OPTION_A_GO_FD=str(gr),E_CHILD_PID=str(c/'child.pid'))
    p=subprocess.Popen([sys.executable,'-B',str(SRC/'compact_admission.py'),action,str(c/'registry/compact-config.json'),str(file(c,request))],
        env=env,pass_fds=(rw,gr),stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
    os.close(rw);os.close(gr)
    if not select.select([rr],[],[],10)[0] or os.read(rr,1)!=b'P':
        p.kill();out=p.communicate(timeout=3);raise AssertionError(('boundary not reached',point,out))
    os.close(rr);return p,gw
def finish(p,gate):
    os.write(gate,b'G');os.close(gate);out,err=p.communicate(timeout=25)
    assert p.returncode in [0,2],(p.returncode,out,err)
    return json.loads(out)

class Integration(unittest.TestCase):
    def ok(self,value):self.assertTrue(value.get('ok'),value);return value
    def no(self,value,reason=None):
        self.assertFalse(value['ok'],value)
        if reason:self.assertIn(reason,value.get('refused',value.get('error','')))
        return value
    def case(self,name,n=1):
        c=FIXTURES/name;c.mkdir(mode=0o700)
        for d in ['roms','aliases','issuer','legacy-journals']:(c/d).mkdir(mode=0o700)
        tx=None
        for i in range(n):
            s,d=('s.bin','d.bin') if i==0 else (f's{i}.bin',f'd{i}.bin')
            (c/'roms'/s).write_bytes(f'APPROVED-ORIGINAL-{i}'.encode())
            entry=prepare(c,'a',s,d)
            if tx is None:tx=entry
            else:tx['entries']+=entry['entries']
        (c/'approved.json').write_bytes(e.canonical(tx))
        self.ok(issuer(c,'provision-issuer'))
        adapter.create(c/'registry',[c/'roms',c/'aliases'],c/'issuer/public-verifier.json')
        t=self.ok(cmd(c,'admit',tx))['token'];self.assertEqual(status(c)['claims'],3*n)
        initialized=self.ok(cmd(c,'initialize',ticket(t)));self.ok(issuer(c,'register-issuer'))
        return c,initialized['token'],tx
    def apply(self,c,t,**kw):return self.ok(cmd(c,'apply',ticket(t,approval=grant(c,'Apply'),**kw)))
    def undo(self,c,t,**kw):return self.ok(cmd(c,'undo',ticket(t,approval=grant(c,'Undo'),**kw)))
    def restored(self,c,tx):
        for i,entry in enumerate(tx['entries']):
            p=Path(entry['source_path']);self.assertEqual(p.read_bytes(),f'APPROVED-ORIGINAL-{i}'.encode())
            self.assertEqual((p.stat().st_dev,p.stat().st_ino),(entry['identity']['dev'],entry['identity']['ino']))
            self.assertFalse(os.path.lexists(entry['destination_path']))
    def test_a1_shared_object_and_both_slots(self):
        c,t,tx=self.case('shared-claims')
        os.link(c/'roms/s.bin',c/'aliases/alias.bin')
        alias=prepare(c,'b','alias.bin','other.bin',c/'aliases')
        self.no(cmd(c,'admit',alias),'owned object')
        (c/'roms/e.bin').write_bytes(b'OTHER')
        self.no(cmd(c,'admit',prepare(c,'c','e.bin','d.bin')),'owned object or name slot')
        applied=self.apply(c,t);t=applied['token']
        self.no(cmd(c,'admit',prepare(c,'d','e.bin','s.bin')),'owned object or name slot')
        self.assertEqual((c/'roms/d.bin').read_bytes(),b'APPROVED-ORIGINAL-0')
        self.assertEqual((c/'aliases/alias.bin').stat().st_ino,tx['entries'][0]['identity']['ino'])
        OBS.append({'case':'shared-claims','alias_and_both_slots_refused_before_mutation':True,'claims':status(c)['claims']})
    def test_a2_participating_rename_against_undo(self):
        c,t,tx=self.case('participating-race');t=self.apply(c,t)['token']
        (c/'roms/e.bin').write_bytes(b'OTHER-B')
        x=prepare(c,'x','d.bin','t.bin');y=prepare(c,'y','e.bin','d.bin')
        p,g=pending(c,'undo',ticket(t,approval=grant(c,'Undo')),'undo-before')
        self.no(cmd(c,'admit',x),'busy');self.no(cmd(c,'admit',y),'busy')
        self.assertFalse((c/'roms/t.bin').exists());self.assertEqual((c/'roms/d.bin').read_bytes(),b'APPROVED-ORIGINAL-0')
        result=self.ok(finish(p,g));t=result['token'];self.restored(c,tx)
        self.no(cmd(c,'admit',y),'owned object or name slot')
        before=checkpoint(c);self.ok(cmd(c,'release',ticket(t)))
        self.assertEqual(status(c)['claims'],0);self.assertEqual(checkpoint(c),before)
        self.ok(cmd(c,'admit',y))
        # The inherited compact namespace is deliberately NOT reused/deleted.
        OBS.append({'case':'participating-undo-race','both_contenders_refused_before_core':True,'correct_original_restored':True,'release_verified':True,'next_admission_only':True})
    def test_b_multifile_crash_requires_genuine_signed_restart(self):
        c,t,tx=self.case('signed-restart',3)
        initial_size=container(c).stat().st_size
        applied_grant=grant(c,'Apply')
        self.no(cmd(c,'apply',ticket(t,approval=applied_grant,crash_before_applied=1)),'terminated 73')
        now=self.ok(status(c));self.assertEqual(now['claims'],9);self.assertEqual(now['token']['phase'],'INFLIGHT')
        view=self.ok(cmd(c,'inspect',{'id':'a'}))['view']
        self.assertEqual(view['entries'],['Applied','ApplyUnresolved','Pending'])
        for i in [0,1]:
            p=c/'roms'/('d.bin' if i==0 else 'd1.bin');self.assertEqual(p.read_bytes(),f'APPROVED-ORIGINAL-{i}'.encode())
        self.assertEqual((c/'roms/s2.bin').read_bytes(),b'APPROVED-ORIGINAL-2')
        before=checkpoint(c)
        self.no(cmd(c,'recover',ticket(now['token'])),'genuine signed restart approval required')
        self.assertEqual(checkpoint(c),before);self.assertEqual(status(c)['claims'],9)
        forged=grant(c,'Undo');path=c/'issuer'/('grant-'+forged['nonce']);record=load(path);record['signature'][0]^=1;path.write_bytes(e.canonical(record))
        self.no(cmd(c,'recover',ticket(status(c)['token'],approval=forged)),'signature invalid')
        self.assertEqual(checkpoint(c),before);self.assertFalse((c/'issuer'/('used-'+forged['nonce'])).exists())
        substituted=grant(c,'Undo');substituted['context']['verifier']['public_key'][0]^=1
        self.no(cmd(c,'recover',ticket(status(c)['token'],approval=substituted)),'select its own issuer')
        self.assertEqual(checkpoint(c),before)
        genuine=grant(c,'Undo')
        recovered=self.ok(cmd(c,'recover',ticket(status(c)['token'],approval=genuine)))
        receipt=recovered['compact']['receipt'];self.assertEqual(receipt['transaction']['state'],'rolled_back')
        self.assertEqual([v['state'] for v in receipt['transaction']['entries']],['rolled_back','rolled_back','skipped'])
        self.assertTrue((c/'issuer'/('used-'+genuine['nonce'])).is_file());self.restored(c,tx)
        self.assertEqual(container(c).stat().st_size,initial_size)
        self.ok(cmd(c,'release',ticket(recovered['token'])));self.assertEqual(status(c)['claims'],0)
        OBS.append({'case':'signed-multifile-restart','real_worker_exit':73,'claims_after_death':9,'incomplete_entries':view['entries'],'unsigned_forged_and_substituted_issuer_refused':True,'genuine_ed25519_grant_consumed':True,'complete_receipt_entries':['rolled_back','rolled_back','skipped'],'originals_restored':3,'fixed_container_bytes':initial_size})
    def test_c1_stale_receipt_duplicate_grant_and_retirement(self):
        c,t,tx=self.case('stale-and-replay');applied=self.apply(c,t);old=copy.deepcopy(applied['compact']['receipt'])
        undone=self.undo(c,applied['token']);t=undone['token'];before=checkpoint(c)
        signed=grant(c,'Undo')
        self.no(cmd(c,'verify-checkpoint',ticket(t,approval=signed,receipt=old)),'stale complete receipt')
        self.assertEqual(checkpoint(c),before);self.assertEqual(status(c)['claims'],3)
        # Use the still-unconsumed grant: rejection preceded repair/consumption.
        recovered=self.ok(cmd(c,'recover',ticket(status(c)['token'],approval=signed)))
        self.assertEqual(checkpoint(c),before);self.assertTrue((c/'issuer'/('used-'+signed['nonce'])).exists())
        self.no(cmd(c,'undo',ticket(recovered['token'],approval=signed)))
        self.assertEqual(checkpoint(c),before);self.assertEqual(status(c)['claims'],3)
        recovered=self.ok(cmd(c,'recover',ticket(status(c)['token'],approval=grant(c,'Undo'))))
        self.ok(cmd(c,'release',ticket(recovered['token'])))
        self.no(cmd(c,'undo',ticket(status(c)['token'],approval=grant(c,'Undo'))),'retired')
        self.assertEqual(checkpoint(c),before);self.restored(c,tx)
        OBS.append({'case':'stale-checkpoint-and-replay','old_complete_receipt_refused_before_repair':True,'duplicate_signed_grant_refused_with_fresh_request_token':True,'bytes_unchanged':True,'retired_ID_refused':True})
    def test_c2_wrong_ids_and_premature_release(self):
        c,t,tx=self.case('identity-binding');self.no(cmd(c,'release',ticket(t)),'Undo not verified')
        applied=self.apply(c,t);t=applied['token'];self.no(cmd(c,'release',ticket(t)),'Undo not verified')
        before=checkpoint(c);signed=grant(c,'Undo')
        self.no(cmd(c,'undo',dict(id='foreign',token=t,approval=signed)),'no admitted transaction')
        bad=copy.deepcopy(applied['compact']['receipt']);bad['transaction']['transaction_id']='foreign'
        self.no(cmd(c,'undo',ticket(t,approval=signed,receipt=bad)),'stale complete receipt')
        self.assertEqual(checkpoint(c),before);self.assertEqual(status(c)['claims'],3)
        self.assertFalse((c/'issuer'/('used-'+signed['nonce'])).exists())
        recovered=self.ok(cmd(c,'recover',ticket(status(c)['token'],approval=signed)))
        self.restored(c,tx);self.ok(cmd(c,'release',ticket(recovered['token'])))
        OBS.append({'case':'transaction-identity-and-release','wrong_IDs_refused_before_mutation':True,'premature_release_refused':True,'claims_retained':True})
    def test_c3_wrong_action_burns_approval_before_execution(self):
        c,t,tx=self.case('wrong-action');signed=grant(c,'Apply');before=checkpoint(c)
        self.no(cmd(c,'undo',ticket(t,approval=signed)),'consumed grant differs')
        self.assertTrue((c/'issuer'/('used-'+signed['nonce'])).is_file());self.assertEqual(checkpoint(c),before);self.restored(c,tx)
        self.no(cmd(c,'recover',ticket(status(c)['token'],approval=signed)))
        done=self.ok(cmd(c,'recover',ticket(status(c)['token'],approval=grant(c,'Undo'))))
        self.assertEqual([v['state'] for v in done['compact']['receipt']['transaction']['entries']],['skipped'])
        self.ok(cmd(c,'release',ticket(done['token'])));self.restored(c,tx)
        OBS.append({'case':'wrong-action-consumption','genuine_wrong_action_grant_burned':True,'replay_refused':True,'no_file_mutation':True})
    def test_d_nonparticipating_legacy_writer_still_interferes(self):
        c,t,tx=self.case('nonparticipating-defect');t=self.apply(c,t)['token']
        (c/'roms/e.bin').write_bytes(b'UNRELATED-B');inode_b=(c/'roms/e.bin').stat().st_ino
        x=prepare(c,'x','d.bin','t.bin')
        p,g=pending(c,'undo',ticket(t,approval=grant(c,'Undo')),'undo-before')
        self.assertEqual(legacy(c,'apply',x)['state'],'Applied')
        y=prepare(c,'y','e.bin','d.bin');self.assertEqual(legacy(c,'apply',y)['state'],'Applied')
        result=finish(p,g);self.assertFalse(result['ok'])
        self.assertEqual(result['compact']['receipt']['transaction']['state'],'rollback_failed')
        self.assertIn('restored source identity does not match',result['compact']['core_message'])
        self.assertEqual((c/'roms/t.bin').read_bytes(),b'APPROVED-ORIGINAL-0');self.assertEqual((c/'roms/t.bin').stat().st_ino,tx['entries'][0]['identity']['ino'])
        self.assertEqual((c/'roms/s.bin').read_bytes(),b'UNRELATED-B');self.assertEqual((c/'roms/s.bin').stat().st_ino,inode_b)
        self.assertEqual(status(c)['claims'],3);self.no(cmd(c,'release',ticket(result['token'])),'Undo not verified')
        OBS.append({'case':'nonparticipating-writer','prevented':False,'detection':'AFTER wrong-object mutation','A':'t.bin original inode','B':'s.bin unrelated original inode','core':'RollbackFailed','claims_retained':True,'outside_Contract_E':True})
    def test_b2_wrapper_death_does_not_release_live_worker(self):
        c,t,tx=self.case('wrapper-worker-death',2)
        p,g=pending(c,'apply',ticket(t,approval=grant(c,'Apply')),'move-after')
        pid=int((c/'child.pid').read_text());pidfd=os.pidfd_open(pid)
        try:
            p.kill();p.communicate(timeout=3)
            self.no(status(c),'busy')
            self.assertEqual((c/'roms/d.bin').read_bytes(),b'APPROVED-ORIGINAL-0')
            signal.pidfd_send_signal(pidfd,signal.SIGKILL)
            self.assertTrue(select.select([pidfd],[],[],5)[0]);os.close(g);g=None
        finally:
            if g is not None:os.close(g);signal.pidfd_send_signal(pidfd,signal.SIGKILL)
            os.close(pidfd)
        now=self.ok(status(c));self.assertEqual(now['claims'],6);self.assertEqual(now['token']['phase'],'INFLIGHT')
        done=self.ok(cmd(c,'recover',ticket(now['token'],approval=grant(c,'Undo'))))
        self.restored(c,tx);self.ok(cmd(c,'release',ticket(done['token'])))
        OBS.append({'case':'wrapper-worker-death','live_worker_retained_inherited_scope_lock':True,'claims_after_both_deaths':6,'signed_recovery_restored':2})
    def test_l_unenrolled_legacy_undo_preserves_large_receipts(self):
        measurements=[]
        for count in [75,100]:
            c=FIXTURES/f'legacy-{count}';c.mkdir(mode=0o700)
            for d in ['roms','legacy-journals']:(c/d).mkdir(mode=0o700)
            originals={}
            for i in range(count):
                p=c/'roms'/f's{i:03}.bin';p.write_bytes(f'LEGACY-{i}'.encode());originals[p.name]=(p.read_bytes(),p.stat().st_ino)
            path=c/'large-approved.json'
            p=subprocess.run([str(ROOT/'build/bin/legacy-driver'),'prepare',str(c/'roms'),'legacy','s000.bin','d000.bin',str(path),str(count),'300000'],env=ENV,capture_output=True,text=True,timeout=10)
            self.assertEqual(p.returncode,0,p.stderr)
            applied=legacy(c,'apply',load(path));self.assertEqual(applied['state'],'Applied')
            journal=c/'legacy-journals/legacy.json';size=journal.stat().st_size;self.assertGreater(size,256*1024)
            undone=legacy(c,'undo',load(journal));self.assertEqual(undone['state'],'RolledBack')
            final=load(journal);self.assertTrue(all(x['state']=='rolled_back' for x in final['entries']))
            self.assertEqual(final['opaque_preserved'],'x'*300000)
            for name,(payload,inode) in originals.items():
                p=c/'roms'/name;self.assertEqual(p.read_bytes(),payload);self.assertEqual(p.stat().st_ino,inode)
                self.assertFalse((c/'roms'/name.replace('s','d',1)).exists())
            self.assertFalse((c/'roms/emuwiz-synthetic-recovery-v2').exists())
            measurements.append({'entries':count,'checkpoint_bytes':size,'originals_restored':count,'inodes_preserved':True,'opaque_metadata_bytes':300000})
        OBS.append({'case':'unenrolled-legacy','measurements':measurements,'compact_hook_and_donor_capacity_policy_absent':True})

if __name__=='__main__':
    assert os.geteuid()!=0
    suite=unittest.defaultTestLoader.loadTestsFromNames(sys.argv[1:],sys.modules[__name__]) if len(sys.argv)>1 else unittest.defaultTestLoader.loadTestsFromTestCase(Integration)
    result=unittest.TextTestRunner(verbosity=2).run(suite)
    (ROOT/'evidence'/f'integration-results-{TAG}.json').write_text(json.dumps({'tests':result.testsRun,'failures':len(result.failures),'errors':len(result.errors),'observations':OBS},indent=2)+'\n')
    raise SystemExit(not result.wasSuccessful())
