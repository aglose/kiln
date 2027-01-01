"""One-machine diagnostic. Reuse only the worker this exact binary compiled in this same job."""
from hashlib import sha256
from pathlib import Path
import json, os, shutil, sys, subprocess, time

import clean_race as race

seed = race.RACE / "seed"
edit = "core/src/commonMain/kotlin/org/jetbrains/kotlinconf/EventTimeZone.kt"
rows = []

def tree(root, keep):
    files = sorted(f for f in root.rglob("*") if f.is_file() and keep(f))
    return {f.relative_to(root).as_posix(): sha256(f.read_bytes()).hexdigest() for f in files}

def check(output):
    report = json.loads(output)
    assert report["ok"]
    root = race.APP / ".tandoor/debug"
    files = tree(root, lambda p: p.suffix in (".class", ".kotlin_module", ".dex") or p.name == "abi.jar")
    assert any(p.endswith(".kotlin_module") for p in files) and any(p.endswith(".class") for p in files)
    files["apk"] = sha256((race.APP / report["apk"]).read_bytes()).hexdigest()
    files["warnings"] = sha256(json.dumps(report["warnings"], sort_keys=True).encode()).hexdigest()
    print("Fingerprint", len(files), "items including", len(report["warnings"]), "warnings", flush=True)
    return files

def reset(phase):
    race.stop_all()
    race.fresh("tandoor")
    race.wipe(race.HOME,race.STORE,race.NOTHING)
    race.NOTHING.mkdir()
    race.STORE.mkdir()
    (race.HOME / ".android").mkdir(parents=True)
    shutil.copyfile(race.RACE / "debug.keystore",race.HOME / ".android/debug.keystore")
    if phase != "seed":
        file = race.APP / edit
        file.write_text(file.read_text() + "\nprivate fun tandoorOutputsCheck(value: Int): Int = value * 31\n")
        for part in (["files"] if phase == "clean" else ["files","actions"]):
            shutil.copytree(seed / part, race.STORE / part)
    env = race.environment("tandoor")
    del env["JAVA_TOOL_OPTIONS"]
    env["TANDOOR_CACHE"] = "off" if phase=="clean" else "on"
    return env

def timed(root, env, command, stage):
    if stage != "compiler trial": return original(root,env,command,stage)
    done = subprocess.run(command,cwd=root,env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=360)
    if done.returncode:
        print(done.stderr.decode(errors="replace")[-1200:], done.stdout.decode(errors="replace")[-900:])
        raise race.Failed(stage)
    traces = done.stderr.decode(errors="replace").splitlines()
    traces += (race.APP / ".tandoor/debug/worker.log").read_text(errors="replace").splitlines()
    for line in traces:
        if line.startswith("CORE_TIMING "):
            _, key, seconds = line.split()
            assert key not in measures, key
            measures[key]=round(float(seconds),5)
    return done.stdout

original = race.run
race.run = timed
measures = {}
def trial(phase,pair=0):
    env=reset(phase)
    measures.clear()
    race.settle()
    started = time.monotonic()
    if phase=="bridge":
        # Charge the trial for materializing and hashing every worker file.
        shutil.copytree(seed / "worker", race.STORE / "worker")
        assert tree(race.STORE / "worker",lambda p: True)==bridge
        measures["copy_verify"]=round(time.monotonic()-started,4)
    output,stat=race.measured(race.APP,env,race.command("tandoor",False),"reference" if phase in ("seed","clean") else "compiler trial")
    wall = time.monotonic()-started
    race.stop_all()
    report = json.loads(output)
    if phase=="seed":
        seed.mkdir()
        for part in ("files","actions","worker"):
            (race.STORE/part).rename(seed/part)
        return
    actual=check(output)
    built = tree(race.STORE/"worker",lambda p: True)
    assert built==bridge, "bridge bytecode changed"
    if phase=="clean": return actual
    diff=[k for k in reference.keys() | actual.keys() if actual.get(k)!=reference.get(k)]
    if diff: raise race.Failed("clean mismatch: "+str(diff[:8]))
    hit="restored from the action cache"
    kotlin=[s for s in report["steps"] if s["step"].endswith(" kotlin")]
    compiled=[s for s in kotlin if s["why"]!=hit]
    assert [s["step"] for s in compiled]==[":core kotlin"] and len(kotlin)==4
    dex=[s for s in report["steps"] if s["step"].endswith(" dex") and not s["step"].startswith(":")]
    assert len(dex)==212 and all(s["why"]==hit for s in dex)
    assert ("javac" in measures)==(phase=="baseline"), measures
    assert {"classpath","request","chain","execute","operation"} <= measures.keys(), measures
    row=dict(phase=phase,pair=pair,elapsed=round(wall,4),core=round(compiled[0]["seconds"],4),timings=dict(measures),**stat)
    print("PROFILE",json.dumps(row,sort_keys=True),flush=True)
    rows.append(row)

if __name__ == "__main__":
    assert os.environ["APP"]=="kotlinconf" and os.environ["CASE"]=="debug"
    race.prepare()
    env=race.environment("tandoor")
    race.run(race.RACE,env,[Path(env["JAVA_HOME"])/"bin/keytool","-genkeypair","-keystore",race.RACE/"debug.keystore",
            "-storepass","android","-keypass","android","-alias","androiddebugkey","-storetype","JKS","-keyalg","RSA",
            "-keysize","2048","-validity","10000","-dname","CN=Android Debug,O=Android,C=US"],"temporary signing identity")
    trial("seed")
    bridge=tree(seed/"worker",lambda p: True)
    assert bridge and all(f.endswith(".class") for f in bridge)
    print("Bridge classes",len(bridge),"bytes",sum((seed/"worker"/f).stat().st_size for f in bridge))
    reference=trial("clean")
    for pair in range(1,4):
        for phase in (["baseline","bridge"] if pair%2 else ["bridge","baseline"]):
            trial(phase,pair)
    print("All six results match the independent cache-off build, including the signed APK, classes, ABI, metadata, DEX and warnings.")
