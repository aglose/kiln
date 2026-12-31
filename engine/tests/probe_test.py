"""Hosted DuckDuckGo stack experiment. Share the local race's app-only prefix."""
from contextlib import redirect_stdout
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct

import local_race as race

ENGINES = ("main", "base", "delegates", "candidate")
LIBRARY = ("middle-body", "low-body", "middle-signature", "low-signature")


def lookup_rows(output, root):
    # Compare all hashes and distinguish an empty set from an unknown row.
    # Source names include the checkout or generated-output path.
    result = {}
    for names in output.glob("playDebug/**/names"):
        if not names.is_file():
            continue
        module = names.relative_to(output).as_posix()
        with names.open("rb") as f:
            while size := f.read(2):
                length, = struct.unpack(">H", size)
                path = f.read(length)
                for base, tag in ((output, b"OUT"), (root, b"SRC")):
                    prefix = os.fsencode(base) + b"/"
                    if path.startswith(prefix):
                        path = tag + path[len(prefix)-1:]
                        break
                key = (module, path)
                count, = struct.unpack(">i", f.read(4))
                data = f.read(max(count, 0)*8)
                if key in result or count < -1 or len(data) != max(count, 0)*8:
                    raise ValueError("invalid lookup record")
                result[key] = (count, hashlib.sha256(data).digest())
    for module in ("app", "duckchat-impl", "common-utils"):
        if not any(k.endswith(f"/{module}/names") for k, p in result):
            raise ValueError(f"no {module} lookup rows")
    return result


import re
import subprocess
import time
from collections import Counter

import re, json,hashlib
def suggestion_set(message):
    # Preserve each suggestion and its multiplicity, only discount line wrapping and order inside the list.
    def ordered(match):
        text = re.sub(r"\n        ", " ", match[1])
        choices = []
        depth = start = 0
        for i, c in enumerate(text):
            if c == "<": depth+=1
            if c == ">": depth-=1
            if c == "," and depth == 0:
                choices.append(text[start:i].strip())
                start=i+1
        if depth: return match[0]
        choices.append(text[start:].strip())
        return "  note: similar multibindings: "+json.dumps(sorted(choices))
    return re.sub(r"(?m)^  note: similar multibindings: ([^\n]*(?:\n        [^\n]+)*)",ordered,message)

def normalize(data,arm):
    s=json.dumps(data,sort_keys=True)
    for k,name in ((arm.root,"SRC"),(arm.env["TANDOOR_OUT"],"OUT"),(arm.env["TANDOOR_STORE"],"STORE")):
        s=s.replace(str(k),name)
    return s

def measure(arm, name, case, rev, rows, evidence, **kwargs):
    out=Path(arm.env["TANDOOR_OUT"])/arm.project.variant
    def state():
        return json.loads((out/"state.json").read_bytes())
    old=state()["took"] if case=="test" else {}
    rows[name] = row = arm.build(case,rev,**kwargs)
    if case=="test":
        steps = [{"step": k, "seconds": v} for k,v in state()["took"].items() if old.get(k)!=v]
        row["steps"] = race.profile(steps)
        print(name,row)
    evidence[name,"warnings"] = Counter(normalize(d,arm) for d in arm.warnings)
    evidence[name,"warning-content"] = Counter(normalize(dict(d,message=suggestion_set(d["message"])),arm) for d in arm.warnings)
    row["warnings"]=len(arm.warnings)
    for form in ("warnings","warning-content"):
        row[form+"-digest"]=hashlib.sha256(json.dumps(sorted(evidence[name,form].items())).encode()).hexdigest()
    if case!="test":
        evidence[name,"apk"]=arm.hashes[case]
    else:
        at=out/"settings-api@test"
        evidence[name,"test-classes"]={f.relative_to(at):hashlib.sha256(f.read_bytes()).digest() for f in (at/"kotlin").rglob("*") if f.is_file()}
        assert evidence[name,"test-classes"]
    if case!="prime" or not kwargs.get("clean"):
        evidence[name,"versions"]={k:(v["all"],v["classes"],Path(v["snap"]).name) for k,v in state()["outs"].items() if k.endswith((" kotlin"," abi.jar"))}

def hashes(out,root):
    folder = out/"playDebug"
    versions = json.loads((folder/"state.json").read_bytes())["outs"]
    artifacts = {}
    def digest(f):
        return hashlib.sha256(f.read_bytes()).digest()
    for k,v in versions.items():
        if k.endswith((" kotlin"," abi.jar")):
            artifacts[k]=(v["all"],digest(Path(v["snap"])),digest(folder/"classes"/v["classes"]) if v["classes"] else None)
    assert ":app kotlin" in artifacts and ":settings-api@test kotlin" in artifacts
    lookups=lookup_rows(out,root)
    assert any("@test/" in k for k,p in lookups)
    classes = {f.relative_to(folder):digest(f) for module in ("app","settings-api@test") for f in (folder/module/"kotlin").rglob("*") if f.is_file()}
    print("verified inputs",len(artifacts),len(lookups),len(classes))
    return {"classes":classes,"lookups":lookups,"abi":artifacts}

def compare(a,b):
    same = {}
    for k in a.keys() | b.keys():
        if a.get(k)==b.get(k): continue
        if isinstance(a.get(k),dict) and isinstance(b.get(k),dict):
            diff = [str(name) for name in a[k].keys()|b[k].keys() if a[k].get(name)!=b[k].get(name)]
            print("different",k,len(diff),[x[:95] for x in diff[:3]])
        else: print("different",k)
        same[str(k)] = False
    return same

def setup(arm):
    rows,proof={},{}
    try:
        for n,offline in enumerate((False,True)):
            for case in ("prime","test"):
                measure(arm,case+str(n),case,0,rows,proof,offline=offline)
        return rows,proof
    finally:
        arm.stop()

def negatives(arm,rev,proof):
    test=arm.edits.test
    good=test.read_text()
    for label, broken in [("assertion",good.replace("check(", "check(!(").replace(")\n    }", "))\n    }")),
                          ("compile",good.replace("check(", "noSuchMethodForProbe("))]:
        test.write_text(broken)
        result=subprocess.run(race.command(arm.project,arm.tool,arm.setting,True,True), cwd=arm.root,env=arm.env,capture_output=True,timeout=600)
        d=json.loads(result.stdout)
        print(label, result.returncode, d["failed"], len(d["broken"]))
        assert result.returncode and not d["ok"]
        if label=="assertion":
            assert d["failed"]==1 and d["failures"][0]["name"]==f"revision{rev}"
        else:
            assert d["broken"]
        proof[label]=normalize({k:d[k] for k in ("passed","failed","skipped","failures","broken","warnings")},arm)
        test.write_text(good)
        measure(arm,label+"-recovery","test",rev,{},proof)

def session(arm,r):
    e=arm.edits
    rows,proof={},{}
    arm.hashes.clear()
    def run(name,case=None,n=r,**kwargs):
        measure(arm,name,case or name,n,rows,proof,**kwargs)
    try:
        run("restart")
        hot = r+50
        e.change("app-body",hot)
        run("warm",marker=f"local_app_{hot}_body")
        run("unchanged",same="warm")
        e.change("manifest",r)
        run("manifest")
        e.change("test",r)
        run("first","test")
        run("rerun","test")
        e.change("test",r+10)
        run("second","test",r+10)
        e.change("app-body",r)
        run("app-body",marker=f"local_app_{r}_body")
        e.change("app-body",hot)
        run("undo",same="manifest", marker=f"local_app_{hot}_body")
        e.change("app-signature",r)
        run("app-signature",marker=f"local_app_{hot}_body")
        e.change("test",r+20)
        run("after-signature","test",r+20)
        print("session total",sum(x["seconds"] for x in rows.values()))
        if r==3:
            negatives(arm,r+20,proof)
        return rows,proof
    finally:
        arm.stop()

def trace(arm):
    # Separate untimed session without KSP. Capture actual JVM loader identities.
    folder=arm.temp/(arm.tool+"-trace")
    folder.mkdir()
    arm.env["TANDOOR_JAVA_OPTIONS"]=f"-Xlog:class+load=debug:file={folder}/compiler-%p.log"
    try:
        arm.edits.change("app-body",94)
        arm.build("trace",94,marker="local_app_94_body")
        arm.edits.change("test",94)
        arm.build("test",94)
        arm.edits.change("app-body",95)
        arm.build("trace",95,marker="local_app_95_body")
    finally:
        arm.stop()
        arm.env.pop("TANDOOR_JAVA_OPTIONS")
    compilers=set()
    metro=set()
    for f in folder.glob("*.log"):
        with f.open() as stream:
            for line in stream:
                compiler="org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:" in line
                if compiler or ("dev.zacsweers.metro." in line and " source: file:" in line):
                    detail=next(stream,"")
                    match=re.search(r"loader(?: data)?: (0x[0-9a-f]+)",detail)
                    key=(f.name,match[1] if match else detail.split("loader:")[-1][:65])
                    seen=compilers if compiler else metro
                    if key not in seen: print(line.strip(),detail.strip()[:255])
                    seen.add(key)
    print("loader counts",arm.tool,len(compilers),len(metro),len(metro & compilers))
    return [len(compilers),len(metro),len(metro & compilers)]

def run():
    assert os.environ["APP"]=="duckduckgo" and os.environ["RUNNER_ENVIRONMENT"]=="github-hosted"
    temp=Path(os.environ["RUNNER_TEMP"])
    arms=race.prepare_projects("duckduckgo",temp)
    arms["gradle"].stop()
    keys=("main","candidate")
    lock=arms["main"].lock.decode()
    for line in lock.splitlines():
        if line.startswith("library ") and ("metro-compiler-plugin" in line or "kotlin-compiler-embeddable:" in line):
            print("verified plugin lock",line[:100])
    result=dict(main=os.environ["MAIN_SHA"],candidate=os.environ["CANDIDATE_SHA"],warmup={},samples=[],parity=[],loaders={})
    def save():
        Path("metrics.json").write_text(json.dumps(result,indent=2))
    for r in range(4):
        order=race.order(max(r-1,0),int(os.environ["RUNNER_INDEX"])+int(os.environ["REVERSE"]=="true"),keys)
        proof={}
        times={}
        for k in order:
            times[k],proof[k]=session(arms[k],r) if r else setup(arms[k])
            print(k,"free GiB",shutil.disk_usage(temp).free >> 30)
        result["parity"].append(compare(proof["main"],proof["candidate"]))
        if r: result["samples"].append(times)
        else: result["warmup"]=times
        save()
    main=arms["main"]
    checks={k:hashes(Path(arms[k].env["TANDOOR_OUT"]),arms[k].root) for k in keys}
    result["edited"]=compare(checks["main"],checks["candidate"])
    result["clean-apk"]=main.build("clean",3,clean=True,same="app-signature")
    result["clean-test"]=main.build("test",23,clean=True,clean_dir=temp/"clean-3")
    clean=hashes(temp/"clean-3",main.root)
    result["clean"]={k:compare(clean,checks[k]) for k in keys}
    save()
    shutil.rmtree(temp/"clean-3")
    for k in keys:
        result["loaders"][k]=trace(arms[k])
        save()
    # Keep reporting raw ordering, including independent unchanged-policy
    # priming. Flag any pair that differs beyond the order of Metro hints.
    if any(result["parity"][1:]):
        assert "('prime0', 'warnings')" in result["parity"][0], "no control variance"
    for pair in result["parity"]:
        assert all(key in ("('prime0', 'warnings')","('app-signature', 'warnings')") for key in pair), pair
    assert not result["edited"] and not any(result["clean"].values())
    assert result["loaders"]["main"][0]==2 and result["loaders"]["candidate"][0]==1
    assert result["loaders"]["candidate"][1] and not result["loaders"]["candidate"][2]

run()
