import clean_race as r
from pathlib import Path
import json, os, sys, subprocess, time, struct

def patch(root):
    r.probe(root)
    p = Path(root)/'engine/crates/tandoor/src/cache.rs'
    text = p.read_text()
    for old,new in [
     ('let hint = find(&base.clone().latest())?;', '''eprintln!("LOOKUP {step} checking hint");
        let hint = find(&base.clone().latest())?;
        eprintln!("LOOKUP {step} hint found");'''),
     ('let result = find(&a)?;', '''let result = find(&a)?;
        eprintln!("LOOKUP {step} result found");'''),
     ('let looked_up = lookups(result.file(NAMES)?, sources)?;', '''let evidence = result.file(NAMES)?;
        let mut missing = sources.clone();
        let mut unknown = 0;
        let mut duplicate = 0;
        let mut observed = std::collections::HashSet::new();
        rows(evidence, |name,n,data| {
            if !missing.remove(name) { duplicate += 1; }
            if n < 0 { unknown += 1; }
            for b in data[4..].chunks_exact(8) { observed.insert(u64::from_be_bytes(b.try_into().unwrap())); }
            Some(())
        })?;
        let missing = missing.iter().filter(|s| s.ends_with(".kt")).count();
        let looked_up = lookups(evidence, sources);
        eprintln!("LOOKUP {step} missing={missing} duplicate={duplicate} unknown={unknown} known={} complete={}",observed.len(),looked_up.is_some());'''),
     ('(!looked_up.any(changed.get()?.as_ref().ok()?)).then_some((a, result))','''let changes = changed.get()?.as_ref().ok()?;
        eprintln!("LOOKUP {step} changed={} hits={}",changes.len(),changes.intersection(&observed).count());
        (!looked_up?.any(changes)).then_some((a, result))''')]:
        assert text.count(old)==1, old
        text=text.replace(old,new)
    p.write_text(text)

def inspect():
    for f in (r.APP/'.tandoor/debug').glob('*/names'):
        data=f.read_bytes()
        i=0
        rows=generated=unknown=0
        while i<len(data):
            size=struct.unpack_from('>H',data,i)[0]
            path=Path(data[i+2:i+2+size].decode())
            i+=2+size
            n=struct.unpack_from('>i',data,i)[0]
            i+=4+8*max(n,0)
            rows+=1
            generated+=int('.tandoor' in path.parts)
            if n<0:
                unknown+=1
                print('UNKNOWN',f.parent.name,path.relative_to(r.APP),path.stat().st_size if path.is_file() else -1)
        print('ROWS',f.parent.name,rows,'generated',generated,'unknown',unknown)

def run():
    r.prepare()
    for engine in ['db31f66','5dd0676']:
        print('VERSION',engine)
        r.wipe(r.STORE)
        for phase in ['seed','fresh']:
            r.fresh('tandoor')
            trace=r.RACE/'graph'
            trace.unlink(missing_ok=True)
            if phase=='fresh':
                for d in r.STORE.iterdir():
                    if d.name not in ('files','actions'):
                        r.wipe(d) if d.is_dir() else d.unlink()
                f=r.APP/'core/src/commonMain/kotlin/org/jetbrains/kotlinconf/EventTimeZone.kt'
                f.write_text(f.read_text()+'\nprivate fun tandoorOutputsCheck(value: Int): Int = value * 31\n')
            env=dict(r.environment('tandoor'),TANDOOR_CACHE='on',TANDOOR_RACE_GRAPH=str(trace))
            del env['JAVA_TOOL_OPTIONS']
            r.settle()
            t=time.monotonic()
            done=subprocess.run(r.command('tandoor',False,engine=engine),cwd=r.APP,env=env,capture_output=True,text=True)
            wall=time.monotonic()-t
            for line in done.stderr.splitlines():
                if 'LOOKUP ' in line: print(line)
            if done.returncode: raise RuntimeError(done.stdout[-900:],done.stderr[-500:])
            report=json.loads(done.stdout)
            prof=r.analyse([json.loads(line) for line in trace.read_text().splitlines()],wall)
            print('PATH',phase,round(wall,2),prof['path_seconds'],prof['path'])
            for step in report['steps']:
                if step['step'].endswith(' kotlin'):
                    print('STEP',phase,step['step'],round(step['start'],3),round(step['seconds'],3),step['why'][:85])
            if phase=='seed':inspect()
            r.stop_all()

if __name__=='__main__':
    if sys.argv[1]=='probe': patch(sys.argv[2])
    else: run()
