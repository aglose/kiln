import clean_race as r
from pathlib import Path
import json, os, sys, subprocess, time, struct

def inspect():
    for f in (r.APP/'.tandoor/debug').rglob('names'):
        if not f.is_file() or "ic" in f.parts: continue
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
                print('UNKNOWN',f.parent.name,path,path.stat().st_size if path.is_file() else -1)
        print('ROWS',f.parent.name,rows,'generated',generated,'unknown',unknown)

r.prepare()
r.fresh("tandoor")
env=dict(r.environment("tandoor"),TANDOOR_CACHE="on")
del env['JAVA_TOOL_OPTIONS']
r.measured(r.APP,env,r.command("tandoor",False),"seed")
inspect()
r.stop_all()
