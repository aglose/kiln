"""One hosted screen of R8 worker CPU and the critical path, never upload inputs or raw output."""
import json, os, sys, shutil, subprocess, time
from pathlib import Path
from collections import Counter
from threading import Event, Thread
from hashlib import sha256
import clean_race as race
import r8_jit as parity

def instrument():
    race.probe(Path("."))
    def patch(path, before, after):
        path = Path("engine") / path
        s = path.read_text()
        assert s.count(before) == 1
        path.write_text(s.replace(before,after))
    marker = 'o.extend(R8_THRESHOLDS.map(String::from));'
    patch('crates/tandoor/src/engine.rs', marker, marker + '''
            if let Ok(flags) = std::env::var("EXPERIMENT_SHRINK") { o.extend(flags.split_whitespace().map(String::from)); }
    ''')
    patch('crates/tandoor/src/release.rs','let notes = self.noted(q)?;\n            // R8', '''
            let dims: Vec<_> = q.0.iter().filter(|(k,_)|matches!(k.as_str(), "app"|"in"|"lib")).map(|(_,v)| v).collect();
            fs::write("/tmp/program-dims.json",serde_json::to_vec(&dims).unwrap()).unwrap();
            let notes = self.noted(q)?;
            // R8''')
    path='worker/src/tandoor/ComposeMapping.java'
    patch(path,'for (var input : Tools.all(in, "in")) {','long start = System.nanoTime(); for (var input : Tools.all(in, "in")) {')
    patch(path,'merge(source, target, compose);','''long middle = System.nanoTime(); merge(source, target, compose);
        Files.writeString(Path.of("/tmp/mapping-times"), (middle-start)+" "+(System.nanoTime()-middle)+" "+Files.size(source));''')

def prepare():
    app, case, _, variant, _ = race.config()
    if app == race.HOMESAFE:
        # Match the analyzer already on the Gradle side of these sources.
        original = race.environment
        def env(tool):
            e=original(tool)
            # As in the stability fixture the plugin overlay needs its own lock.
            if tool == "tandoor": e.pop("TANDOOR_STRICT_IMPORT",None)
            return e
        race.environment=env
        def stability(tree):
            sys.path.insert(0,str(race.RACE/"source"))
            from scripts.ci import tandoor_stability_native as native
            jars=race.RACE/"jars"
            jars.mkdir()
            tree.rename(race.APP)
            native.overlay(race.APP,race.RACE/"stability",native.artifact(jars,"compose-stability-compiler"))
            race.run(race.APP,env("tandoor"),[Path(os.environ["RUNNER_TEMP"])/"engine/tandoor","lock",":androidApp","--variant",variant],"lock")
            shutil.rmtree(race.APP/".tandoor",ignore_errors=True)
            race.APP.rename(tree)
        if case=="optimized":
            orig=race.prepare_optimized
            def optimized(trees):
                orig(trees)
                stability(trees["tandoor"])
            race.prepare_optimized=optimized
        else:
            orig=race.prepare_bundle
            def bundle(trees,env):
                orig(trees,env)
                stability(trees["tandoor"])
            race.prepare_bundle=bundle
    race.prepare()

def sample(pid_file,done,seen):
    while not done.wait(0.2):
        try:
            pid=int(pid_file.read_text())
            proc=Path("/proc")/str(pid)
            flags=(proc/"cmdline").read_bytes().split(b"\0")
            if b"-XX:FreqInlineSize=100" not in flags: continue
            for f in (proc/"task").glob("*/stat"):
                v=f.read_text()
                name,fields=v[v.index("(")+1:v.rindex(")")],v[v.rindex(")")+2:].split()
                kind=next((p for p in ("C1","C2","GC","VM","ParGC") if name.startswith(p)),"work")
                seen[f.parent.name]=(kind,(int(fields[11])+int(fields[12]))/os.sysconf("SC_CLK_TCK"))
        except (OSError,ValueError): pass

def dims():
    from zipfile import ZipFile
    sizes=[]
    for entry in json.loads(Path("/tmp/program-dims.json").read_text()):
        p=Path(entry)
        if p.is_dir(): sizes.extend(f.stat().st_size for f in p.rglob("*.class"))
        elif p.is_file():
            with ZipFile(p) as z: sizes.extend(f.file_size for f in z.infolist() if f.filename.endswith(".class"))
    return len(sizes),sum(sizes)

def build(name):
    app,case,_,variant,_=race.config()
    race.fresh("tandoor")
    race.forget_derived()
    race.settle()
    trace=race.RACE/"graph"
    trace.unlink(missing_ok=True)
    Path("/tmp/mapping-times").unlink(missing_ok=True)
    flags={"c1":"-XX:TieredStopAtLevel=1","later":" ".join(f"-XX:Tier4{k}Threshold={v*64}" for k,v in (("Invocation",5000),("MinInvocation",600),("Compile",15000),("BackEdge",40000)))}
    env=dict(race.environment("tandoor"),TANDOOR_RACE_GRAPH=str(trace),EXPERIMENT_SHRINK=flags.get(name,""))
    done,seen=Event(),{}
    monitor=Thread(target=sample,args=(race.APP/".tandoor"/variant/"worker.pid",done,seen),daemon=True)
    monitor.start()
    try:
        output,stats=race.measured(race.APP,env,race.command("tandoor",name!="fetch"),"engine build")
    finally:
        done.set()
        monitor.join()
        race.stop_all()
    report=json.loads(output)
    cpu=Counter()
    for kind,value in seen.values(): cpu[kind]+=value
    profile=race.analyse([json.loads(line) for line in trace.read_text().splitlines()],stats["seconds"])
    path=profile["path"]
    phases={x["step"].partition(" ")[2]:round(x["seconds"],3) for x in report["steps"] if x["step"].partition(" ")[2] in ("profile rules","profile","compose mapping","library dex","shrink","java files","apk","bundle","small resources","vital lint")}
    shrink,=(s for s in report["steps"] if s["step"].endswith(" shrink"))
    scan=Path("/tmp/mapping-times")
    mapping=[round(x/1e6,2) for x in map(int,scan.read_text().split())] if scan.exists() else []
    files,warnings=parity.outputs(report,signed=app==race.HOMESAFE)
    if app==race.HOMESAFE:
        stability={f.relative_to(race.RACE):sha256(f.read_bytes()).digest() for f in (race.RACE/"stability").rglob("stability-info.json")}
        if len(stability)!=11: raise RuntimeError("missing stability reports")
        files.update(stability)
    print("RESULT",json.dumps(dict(app=app,case=case,setting=name,settings=report["settings"],**stats,phases=phases,r8cpu={k:round(v,1) for k,v in cpu.items()},classes=dims(),scan_merge_ms_and_MB=mapping,before=round(shrink["start"],2),after=round(stats["seconds"]-shrink["start"]-shrink["seconds"],2),critical=profile["on_path"],outside=profile["outside_seconds"],nfiles=len(files),warnings=len(warnings))),flush=True)
    return files,warnings

def main():
    app,case,*_=race.config()
    prepare()
    first=build("fetch")
    alt="c1" if app==race.KOTLINCONF else "later"
    order=["base",alt] if case=="optimized" else [alt,"base"]
    pair={name:build(name) for name in order}
    parity.compare(first,pair["base"],pair[alt])

if __name__=="__main__":
    if os.environ.get("RUNNER_ENVIRONMENT")!="github-hosted": raise SystemExit("hosted runners only")
    if "instrument" in sys.argv: instrument()
    else:
        try: main()
        except Exception as e:
            if os.environ.get("APP")=="kotlinconf": raise
            import traceback
            sys.exit(f"stopped {type(e).__name__} at {[f.lineno for f in traceback.extract_tb(e.__traceback__)]}")
        finally: race.wipe(race.RACE)
