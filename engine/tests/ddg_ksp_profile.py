"""Branch-only probe for calls made by the ordinary DuckDuckGo build."""
from collections import Counter
from pathlib import Path
import json, os, shutil, sys, tempfile, time

from duckduckgo_profile import VARIANT, measure, prepare, server, sha256
from local_edits import Edits, LEVELS


def fingerprints(out):
    return {str(f.relative_to(out)):sha256(f) for label in ('ksp','schemas') for d in (out/VARIANT).rglob(label)
            if d.is_dir() and d.name == label for f in d.rglob('*') if f.is_file()}


def sample(label, offline=True):
    start=time.monotonic()
    row = measure(root,session,label,offline=offline)
    calls = []
    global offset
    with (out / VARIANT / 'worker.log').open(errors='replace') as stream:
        stream.seek(offset)
        for line in stream:
            if not line.startswith("KSPTRACE "): continue
            header,frames=line.strip().split(" samples")
            _,module,loader,src,libs,*times=header.split()
            values={k:[int(v),int(n)] for k,v,n in (x.split(':') for x in times)}
            calls.append(dict(module=module,loader=loader,src=int(src),libs=int(libs),times=values,
                              samples={k:int(v) for k,v in (x.rsplit(':',1) for x in frames.split())}))
        offset=stream.tell()
    ksp = {k:round(v["seconds"],4) for k,v in row['compilers'].items() if k.endswith(" ksp")}
    if ksp: assert calls
    summary, sampled = Counter(),Counter()
    for call in calls:
        for k,(us,n) in call['times'].items():
            summary[k.rsplit('.',1)[-1]] += us
        sampled.update(call['samples'])
    print(label,'steps',len(ksp),'calls',len(calls),'loaders',len(set(c['loader'] for c in calls)),
          {k:round(v/1e6,3) for k,v in summary.items()},sampled.most_common(15),flush=True)
    rows.append(dict(label=label,seconds=row['seconds'],rss=row['peak_rss_kib'],ksp=ksp,calls=calls))
    Path(sys.argv[2]).write_text(json.dumps(rows))
    return row['sha256']


with tempfile.TemporaryDirectory() as temp:
    root,out=Path(temp)/'project',Path(temp)/'outputs'
    os.environ['TANDOOR_OUT']=str(root/'.tandoor')
    prepare(Path(sys.argv[1]).resolve(),root,VARIANT)
    edits=Edits(root,'duckduckgo')
    rows=[]
    with server(root,out) as session:
        offset=0
        base=sample('initial',False)
        assert sample('unchanged')==base
        edits.change('app-body',1)
        assert sample('app-body')!=base
        edits.change('app-body',0)
        assert sample('undo')==base
        for level in LEVELS:
            edits.change(level+'-signature',1)
            apk=sample(level+'-signature')
        generated=fingerprints(out)
        assert generated
    shutil.rmtree(out)
    with server(root,out) as session:
        offset=0
        assert sample('clean')==apk and generated==fingerprints(out)
    print('Signed APK and all generated KSP and schema files match clean.')
