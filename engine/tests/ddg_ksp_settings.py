"""Screen only on hosted Linux using the same binary, app, directories and checked inputs."""
import hashlib, json, os, shutil, subprocess, sys, tempfile, time
from collections import Counter
from itertools import zip_longest
from pathlib import Path
from duckduckgo_profile import VARIANT, measure, prepare, server, sha256
from local_edits import Edits, LEVELS
import duckduckgo_profile as profile

assert os.environ['RUNNER_ENVIRONMENT']=='github-hosted' and os.environ['TANDOOR_CACHE']=='off'
rows=[]
expected={}
failures=[]
real=profile.tandoor
def capture(*args,**kw):
    result=real(*args,**kw)
    capture.warnings=result['warnings']
    return result
profile.tandoor=capture


def warning_differences(a,b):
    def records(lines):
        return Counter(json.dumps(x,sort_keys=True) for x in lines)
    def summary(w):
        if w is None: return None
        lines=w['message'].splitlines()
        return dict(file=w['file'],line=w['line'],column=w['column'],
                    origin=lines[0][:380] if lines else '',frames=len(lines)-1,
                    tail=[l[:180] for l in lines[1:][-3:]])
    def missing(left,right):
        diff=records(left)-records(right)
        return dict(count=sum(diff.values()),sample=summary(json.loads(next(iter(diff)))) if diff else None)
    i,(first,second)=next((i,p) for i,p in enumerate(zip_longest(a,b)) if p[0]!=p[1])
    lines=lambda w: (w or {}).get('message','').splitlines()
    frame=next(((j,(f or '')[:240],(g or '')[:240]) for j,(f,g) in
                enumerate(zip_longest(lines(first),lines(second))) if f!=g),None)
    return dict(index=i,before=summary(first),after=summary(second),first_line_diff=frame,
                removed=missing(a,b),added=missing(b,a))


def tree():
    files={}
    for rootdir, dirs, names in os.walk(out/VARIANT):
        path=Path(rootdir)
        rel=path.relative_to(out/VARIANT)
        # The previous and saving directories hold undo history, not live outputs.
        dirs[:] = [d for d in dirs if d not in ('ksp-previous','ksp-saving')]
        if 'ksp' in rel.parts or 'schemas' in rel.parts:
            for name in names:
                files[str(rel/name)]=sha256(path/name)
    assert files
    return files


def sample(case,offline=True):
    row=measure(root,session,case,offline=offline)
    ksp=[(k,v) for k,v in row['compilers'].items() if k.endswith(' ksp')]
    details=dict(setting=setting,case=case,elapsed=row['seconds'],rss=row['peak_rss_kib'],calls=len(ksp),
                 ksp=round(sum(v['seconds'] for _,v in ksp),3),
                 app=round(row['_seconds'].get(':app ksp',0),3),
                 kotlin=round(sum(v['seconds'] for k,v in row['compilers'].items() if k.endswith(' kotlin')),3),
                 warnings=len(capture.warnings))
    print('screen',details,flush=True)
    if case=='restart': assert not row['ran']
    if case.endswith('-signature'):
        assert not any(v['restored'] for k,v in ksp)
        assert len(ksp)=={'app-signature':1,'middle-signature':2,'low-signature':60}[case]
    if case not in ('initial','clean'):
        compare=[row['sha256'],capture.warnings, sorted(row['_steps'])]
        if case.endswith('-signature'): compare.append(tree())
        if case in expected:
            keys=['apk','warnings','steps','files']
            diff=[keys[i] for i,(a,b) in enumerate(zip(expected[case],compare)) if a!=b]
            if diff:
                failures.append((setting,case,diff))
                details['mismatch']=diff
                if 'warnings' in diff:
                    details['diagnostics']=warning_differences(expected[case][1],capture.warnings)
                print('mismatch',json.dumps(details),flush=True)
        else: expected[case]=compare
    if case=='clean':
        assert row['sha256']==expected['low-signature'][0]
        live,before=tree(),expected['low-signature'][3]
        print('clean output files',len(live),'incremental',len(before),'missing',len(before.keys()-live.keys()),'new',len(live.keys()-before.keys()),'different',sum(before[k]!=live[k] for k in before.keys()&live.keys()))
        assert live==before
    rows.append(details)
    Path(sys.argv[2]).write_text(json.dumps(rows,indent=1))
    return row['sha256']


def reset():
    for level in LEVELS:
        edits.change(level+'-signature',0)
    edits.change('app-body',0)


def screen(options):
    os.environ['TANDOOR_JAVA_OPTIONS']=options
    reset()
    start=time.monotonic()
    subprocess.run(['cp','-a','--reflink=auto',seed,out],check=True)
    print('copy',round(time.monotonic()-start,3),flush=True)
    global session
    with server(root,out) as session:
        assert sample('restart')==initial
        edits.change('app-body',51)
        warm=sample('warm')
        pid=int((out / VARIANT / 'worker.pid').read_text())
        args=Path(f'/proc/{pid}/cmdline').read_bytes().split(b'\0')
        assert all(o.encode() in args for o in options.split())
        edits.change('app-body',1)
        assert sample('app-body')!=warm
        edits.change('app-body',51)
        assert sample('undo')==warm
        previous=warm
        for level in LEVELS:
            case=level+'-signature'
            edits.change(case,1)
            current=sample(case)
            assert current!=previous
            previous=current
    shutil.rmtree(out)


def scale(x):
    return '-XX:CompileCommand=quiet '+' '.join(f'-XX:CompileCommand=CompileThresholdScaling,{prefix}/*.*,{x}' for prefix in ('ksp','com/google/devtools/ksp'))


with tempfile.TemporaryDirectory() as temp:
    root,out,seed=(Path(temp)/name for name in ('project','out','seed'))
    os.environ['TANDOOR_OUT']=str(root/'.tandoor')
    prepare(Path(sys.argv[1]).resolve(),root,VARIANT)
    edits=Edits(root,'duckduckgo')
    setting='setup'
    with server(root,out) as session:
        initial=sample('initial',False)
    out.rename(seed)
    directives=Path(temp)/"ksp-directives.json"
    directives.write_text(json.dumps([dict(match=["ksp/*.*","com/google/devtools/ksp/*.*"],c2={"Exclude":True})]))
    c1=f"-XX:+UnlockDiagnosticVMOptions -XX:CompilerDirectivesFile={directives}"
    for setting,options in [('main',''),('c1',c1),('later',scale(4.0)),('main-again','')]:
        screen(options)
    setting='verify'
    del os.environ['TANDOOR_JAVA_OPTIONS']
    with server(root,out) as session:
        sample('clean')
    assert not failures,failures
    print('All arm outputs, steps and warnings matched. Final APK and generated KSP files matched clean.')
