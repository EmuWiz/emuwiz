"""Create a NEW private state directory, build isolated drivers and run tests."""
from pathlib import Path
import argparse,json,os,subprocess,sys
sys.dont_write_bytecode=True
import build

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--state-root',type=Path,required=True)
    args=parser.parse_args();root=args.state_root.absolute()
    if os.geteuid()==0:raise SystemExit('Unprivileged synthetic test only')
    root.mkdir(mode=0o700)
    for name in ['home','config','data','cache','tmp','fixtures','evidence']:(root/name).mkdir(mode=0o700)
    env=dict(os.environ,HOME=str(root/'home'),XDG_CONFIG_HOME=str(root/'config'),XDG_DATA_HOME=str(root/'data'),XDG_CACHE_HOME=str(root/'cache'),TMPDIR=str(root/'tmp'),EMUWIZ_ENROLLED_TEST_STATE=str(root),PYTHONDONTWRITEBYTECODE='1')
    for name in list(env):
        if name.startswith(('E_','EMUWIZ_OPTION_A_')) or name=='LD_PRELOAD':env.pop(name)
    os.environ.update({k:env[k] for k in ['HOME','XDG_CONFIG_HOME','XDG_DATA_HOME','XDG_CACHE_HOME','TMPDIR']})
    build.build(root)
    with (root/'evidence/tests.log').open('w') as log:
        p=subprocess.run([sys.executable,'-B',str(Path(__file__).with_name('tests.py'))],env=env,stdout=log,stderr=subprocess.STDOUT)
    print(json.dumps({'state_root':str(root),'returncode':p.returncode,'results':str(root/'evidence/integration-results-initial.json')}))
    return p.returncode

if __name__=='__main__':raise SystemExit(main())
