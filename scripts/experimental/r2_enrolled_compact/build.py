"""Build isolated test drivers from pinned Git objects; never alter Cargo caches."""
from pathlib import Path
import hashlib, json, os, subprocess

HERE=Path(__file__).resolve().parent
REPO=HERE.parents[2]
MAIN='20de32b077d4249f18c5b2a79774ec90e502cefa'
FOUNDATION='4ab8eefb04e27c0f3134c19bfedaff509e03c174'
SUPPORT=Path('/home/davedap/.cache/emuwiz-cargo-targets/emuwiz-r3-integration-20261013-310ef6087a0c/debug')
CORE_HASH='8ababd567ec8eb0cff4585d7742f0670edf39b6011ccaf434e53457d4629f8b1'
PREFIX='crates/archivefs-core/src/'
MODULES=['executor','journal','rollback','reconcile','preflight','identity','dirsync','noclobber','replacement','exact_resume','history']

def build(state):
    state=Path(state); out=state/'build'; src=out/'source'; src.mkdir(parents=True,exist_ok=True)
    (out/'bin').mkdir(exist_ok=True); (src/'atomic_text').mkdir(exist_ok=True); (src/'compact').mkdir(exist_ok=True)
    records=[]
    def blob(ref,path):return subprocess.check_output(['git','show',ref+':'+PREFIX+path],cwd=REPO).decode()
    def save(name,text,ref=None,path=None,changes=None):
        p=src/name;p.write_text(text)
        records.append({'generated':name,'git_ref':ref,'git_path':PREFIX+path if path else None,
                        'original_git_sha256':hashlib.sha256(blob(ref,path).encode()).hexdigest() if ref and path else None,
                        'sha256':hashlib.sha256(p.read_bytes()).hexdigest(),'changes':changes or []})
    for m in MODULES:save(m+'.rs',blob(MAIN,'dat/rename_apply/'+m+'.rs'),MAIN,'dat/rename_apply/'+m+'.rs')
    for p in ['app_dirs.rs','atomic_text.rs','atomic_text/parent_dir.rs']:
        save(p,blob(MAIN,p),MAIN,p)
    # atomic_text uses an explicit path relative to its containing module.
    save('parent_dir.rs',blob(MAIN,'atomic_text/parent_dir.rs'),MAIN,'atomic_text/parent_dir.rs')
    journal=blob(MAIN,'dat/rename_apply/journal.rs')
    signature='pub fn write_journal(dir: &Path, transaction: &RenameTransaction) -> Result<(), ArchiveFsError> {'
    assert signature in journal
    hooked=journal.replace(signature,signature.replace('&RenameTransaction','&mut RenameTransaction')+'''
    if let Some(result) = super::compact_recovery::synthetic_checkpoint(dir, transaction) {
        return result.map_err(|e| ArchiveFsError::Config(e.to_string()));
    }''',1).replace('write_journal(dir, &transaction)?;', 'write_journal(dir, &mut transaction)?;')
    save('hooked_journal.rs',hooked,MAIN,'dat/rename_apply/journal.rs',
         ['Standalone driver only: mutable checkpoint handoff and existing 4ab8 synthetic hook; one internal mutable call. Legacy driver uses original file.'])
    for module,old,new in [
        ('reconcile','fn classify_entry(entry:','pub(crate) fn classify_entry(entry:'),
        ('exact_resume',"fn persist(execution: &ExactResumeExecution<'_>)","fn persist(execution: &mut ExactResumeExecution<'_>)"),
    ]:
        path='dat/rename_apply/'+module+'.rs';text=blob(MAIN,path)
        assert old in text
        save('hooked_'+module+'.rs',text.replace(old,new,1),MAIN,path,
             ['Test executable visibility/mutable-handoff compatibility only; all algorithm bodies retained.'])
    base='dat/rename_apply/compact_recovery/'
    for name in ['storage.rs','integration.rs','integration_recovery.rs','approval.rs','restart.rs','runtime.rs']:
        text=blob(FOUNDATION,base+name); changes=[]
        # The enclosing production cfg(test) is reproduced by this isolated
        # test executable, not by changing any application build feature.
        for test in ['storage_tests.rs','integration_tests.rs']:
            marker='#[path = "'+test+'"]\nmod tests;'
            if marker in text:text=text.replace(marker,'');changes.append('Omit nested test harness registration only.')
        if name=='integration.rs':
            text=text.replace('mod approval;',f'#[path = "{src}/compact/approval.rs"]\nmod approval;')
            text=text.replace('mod restart;',f'#[path = "{src}/compact/restart.rs"]\nmod restart;')
            text+=f'\n#[path = "{HERE}/driver.rs"]\npub(crate) mod enrolled_cli;\n'
            changes.append('Explicit module paths and test CLI child; algorithm unchanged.')
        save('compact/'+name,text,FOUNDATION,base+name,changes)
    compact=blob(MAIN,base+'mod.rs')+f'''
#[path = "{src}/compact/storage.rs"] mod storage;
#[path = "{src}/compact/runtime.rs"] pub mod runtime;
pub(crate) use storage::integration::checkpoint as synthetic_checkpoint;
pub fn test_cli(args: &[String]) -> std::io::Result<serde_json::Value> {{ storage::integration::enrolled_cli::run(args) }}
'''
    save('compact/mod.rs',compact,MAIN,base+'mod.rs',['Attach isolated 4ab8 test modules and CLI only.'])
    donor=blob(FOUNDATION,'dat/rename_apply/journal_store.rs')
    # Extract accepted lease items verbatim, WITHOUT the donor publisher or
    # retained-full-snapshot capacity policy that regressed ordinary Undo.
    lease='''use std::{fs, fs::{File,OpenOptions}, io, path::{Path,PathBuf}};
use std::os::{fd::AsRawFd, unix::fs::{MetadataExt,OpenOptionsExt}};
use crate::ArchiveFsError;
'''
    lease+=donor[donor.index('fn failure('):donor.index('fn receipt(')]
    lease+=donor[donor.index('struct Directory {'):donor.index('fn read_file(')]
    lease+=donor[donor.index('// A transaction lease covers'):donor.index('pub(super) fn dismiss(')]
    save('journal_lease.rs',lease,FOUNDATION,'dat/rename_apply/journal_store.rs',
         ['Verbatim Directory/process-bound/lease item extraction plus imports; no publisher/capacity code.'])
    prefix='''#![allow(dead_code,unused_imports)]
extern crate archivefs_core as support;
pub use support::safe_read;
#[derive(Debug)] pub enum ArchiveFsError { Config(String), Io { path:std::path::PathBuf, source:std::io::Error }, Support(support::ArchiveFsError) }
impl ArchiveFsError { pub fn io(path:impl Into<std::path::PathBuf>,source:std::io::Error)->Self { Self::Io{path:path.into(),source} } }
impl std::fmt::Display for ArchiveFsError { fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result { match self {Self::Config(s)=>write!(f,"{s}"),Self::Io{path,source}=>write!(f,"{}: {source}",path.display()),Self::Support(e)=>write!(f,"{e}")} } }
impl std::error::Error for ArchiveFsError {}
impl From<support::ArchiveFsError> for ArchiveFsError {fn from(e:support::ArchiveFsError)->Self {Self::Support(e)}}
pub type Result<T>=std::result::Result<T,ArchiveFsError>;
'''
    prefix+=f'#[path="{src}/app_dirs.rs"] pub mod app_dirs;\n#[path="{src}/atomic_text.rs"] mod atomic_text;\n'
    prefix+='pub(crate) fn atomic_write_text(p:&std::path::Path,s:&str)->Result<()> { atomic_text::write(p,s) }\n'
    def driver(compact):
        text=prefix+'''pub mod dat {
pub use crate::support::dat::{classification,rename_plan};
pub mod sources {pub(crate) fn now_unix()->u64 {std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|v|v.as_secs()).unwrap_or(0)}}
pub mod rename_apply {
pub use crate::support::dat::rename_apply::model;
'''
        for m in MODULES:
            filename='hooked_'+m if compact and m in ['journal','reconcile','exact_resume'] else m
            text+=f'#[path="{src}/{filename}.rs"] pub mod {m};\n'
        if compact:text+=f'#[path="{src}/compact/mod.rs"] pub mod compact_recovery;\n#[path="{src}/journal_lease.rs"] pub mod journal_store;\n'
        text+='pub use executor::*;pub use preflight::*;pub use model::*;pub use journal::*;pub use rollback::*;\n}}\n'
        if not compact:return text+(HERE/'legacy_cli.rs').read_text()
        return text+'''fn main() {
assert_ne!(unsafe { libc::geteuid() },0,"unprivileged synthetic fixture only");
match dat::rename_apply::compact_recovery::test_cli(&std::env::args().collect::<Vec<_>>()) {
Ok(v)=>println!("{}",v),Err(e)=>{println!("{}",serde_json::json!({"ok":false,"error":e.to_string()}));std::process::exit(2)}
}}
'''
    core=SUPPORT/'deps/libarchivefs_core-be6c96715a12f21f.rlib'
    assert hashlib.sha256(core.read_bytes()).hexdigest()==CORE_HASH,'support artifact identity changed'
    support_paths=['dat/rename_apply/model.rs','safe_read/mod.rs','dat/classification.rs',
        'dat/rename_plan/mod.rs','dat/rename_plan/model.rs','dat/rename_plan/plan.rs',
        'dat/rename_plan/derive.rs','dat/rename_plan/collisions.rs','dat/rename_plan/portability.rs']
    for path in support_paths:assert blob(MAIN,path)==blob('f4b9142b',path),('support type source changed',path)
    meta=json.loads((SUPPORT/'.fingerprint/archivefs-core-be6c96715a12f21f/lib-archivefs_core.json').read_text())
    deps={}
    for name in ['serde','serde_json','sha2','libc','tempfile']:
        wanted=next(d[3] for d in meta['deps'] if d[1]==name); matches=[]
        for f in (SUPPORT/'.fingerprint').glob(name+'-*/lib-'+name):
            try:observed=int.from_bytes(bytes.fromhex(f.read_text().strip()),'little')
            except ValueError:continue
            lib=SUPPORT/'deps'/('lib'+name+'-'+f.parent.name[len(name)+1:]+'.rlib')
            if observed==wanted and lib.exists():matches.append(lib)
        assert len(matches)==1,(name,matches);deps[name]=matches[0]
    deps.update(ring=SUPPORT/'deps/libring-91dd4ea2f4c601ba.rlib',getrandom=SUPPORT/'deps/libgetrandom-cda34c7cca31742d.rlib')
    env=dict(os.environ,HOME=str(state/'home'),TMPDIR=str(state/'tmp'))
    builds=[]
    for kind in ['legacy','compact']:
        source=out/(kind+'_driver.rs');source.write_text(driver(kind=='compact'))
        args=['/home/davedap/.rustup/toolchains/1.97.1-x86_64-unknown-linux-gnu/bin/rustc','--edition=2024','-Awarnings','-L','dependency='+str(SUPPORT/'deps'),'--extern','archivefs_core='+str(core)]
        for name,lib in deps.items():args+=['--extern',name+'='+str(lib)]
        args+=[str(source),'-o',str(out/'bin'/(kind+'-driver'))]
        with (state/'evidence'/('build-'+kind+'.log')).open('w') as log:
            p=subprocess.run(args,env=env,stdout=log,stderr=subprocess.STDOUT)
        builds.append({'driver':kind,'arguments':args,'returncode':p.returncode})
        if p.returncode:raise RuntimeError((state/'evidence'/('build-'+kind+'.log')).read_text()[-12000:])
    subprocess.run(['cc','-Wall','-Wextra','-Werror','-shared','-fPIC','-O2',str(HERE/'interposer.c'),'-ldl','-o',str(out/'bin/interposer.so')],env=env,check=True)
    (state/'evidence/source-build.json').write_text(json.dumps({'main':MAIN,'foundation':FOUNDATION,'support_sha256':CORE_HASH,'support_modules_identical_to_R3':support_paths,'files':records,'builds':builds},indent=2)+'\n')
    return out
