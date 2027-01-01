"""Public engine/example. Test private-branch cache namespace, isolated from every shipping key."""
import hashlib, json, os, shutil, subprocess, sys, time
from pathlib import Path
from zipfile import ZipFile

here = Path(__file__).resolve()
tmp = Path(os.environ["RUNNER_TEMP"])
root = tmp / "bootstrap"
program = tmp / "tandoor-engine"
key = root / "android"
store = root / "store"
app = root / "sample"
cmd = ["tandoor", "build", ":app", "--variant", "debug", "--locked", "--once", "--json"]
entry = Path("~/.cache/tandoor-outputs").expanduser() / os.environ["FAMILY"]
clock = time.monotonic
sha = lambda b: hashlib.sha256(b).hexdigest()
start = root / "start"
done = root / "done"

def reset(edited=True):
    shutil.rmtree(app, ignore_errors=True)
    shutil.copytree("control/engine/example", app)
    if edited:
        f = app / "greeting/src/main/kotlin/tandoor/example/greeting/Greeting.kt"
        orig = f.read_text()
        assert orig.count("Pressed once")==1
        f.write_text(orig.replace("Pressed once", "Tapped once"))
    if store.exists():
        for item in store.iterdir():
            if item.name != "files":
                shutil.rmtree(item) if item.is_dir() else item.unlink()

def memory():
    return int(next(l.split()[1] for l in Path("/proc/meminfo").read_text().splitlines() if l.startswith("MemAvailable:"))) // 1024

def sample():
    lo = initial = memory()
    limit = clock()+600
    while not done.exists() and clock()<limit:
        lo = min(lo, memory())
        time.sleep(.10)
    (root/"peak").write_text(str(initial-lo))

def build(cache, offline=True):
    e = dict(os.environ,TANDOOR_STORE=str(store),ANDROID_USER_HOME=str(key),GRADLE_USER_HOME=str(root/"gradle"),
             TANDOOR_CACHE="on" if cache else "off")
    t = clock()
    report = json.loads(subprocess.check_output(cmd+(["--offline"] if offline else []),cwd=app,env=e))
    secs = round(clock()-t,3)
    assert report["ok"] and report["signed"]
    if start.exists(): done.touch()
    hits = sorted(s["step"] for s in report["steps"] if s["why"]=="restored from the action cache")
    apk = app/report["apk"]
    with ZipFile(apk) as z:
        files = {n:sha(z.read(n)) for n in z.namelist()}
    classes = {str(p.relative_to(app)):sha(p.read_bytes()) for p in (app/".tandoor/debug").rglob("*") if p.is_file() and
               (p.name in ("abi.jar","names") or p.suffix in (".class",".kotlin_module"))}
    assert files and classes
    return dict(apk=sha(apk.read_bytes()),warnings=report["warnings"],entries=files,classes=classes), hits, len(report["steps"])-len(hits), secs

def seed():
    root.mkdir()
    key.mkdir()
    print("CPU",next(l for l in Path("/proc/cpuinfo").read_text().splitlines() if "model name" in l))
    reset(False)
    initial, hits, _, _ = build(True,False)
    assert not hits
    sys.path.insert(0,str(Path("control/actions/compiled-outputs").resolve()))
    import compiled_outputs as c
    assert entry.is_dir() is False
    count,size=c.transfer(store/"actions",entry)
    assert count and size
    print("SEED",count,size)
    reset()
    edited,hits,misses,secs=build(False)
    assert not hits and edited["apk"]!=initial["apk"]
    print("CLEAN",secs,misses,len(edited["entries"]),len(edited["classes"]),len(edited["warnings"]),edited["apk"])
    (root/"clean.json").write_text(json.dumps(edited))

def uploaded():
    # cache/save uploads a copy. Discard the local seed before simulating a fresh runner.
    assert os.environ["FAMILY"] == "bootstrap" + os.environ["GITHUB_RUN_ID"] + "x" + os.environ["INDEX"]
    assert entry.is_dir() and (entry/"ac").is_dir() and (entry/"cas").is_dir()
    shutil.rmtree(entry)

def begin():
    reset()
    shutil.rmtree(program)
    home = root/"installer-home"
    shutil.rmtree(home,ignore_errors=True)
    home.mkdir()
    assert not entry.exists()
    for path in [done,root/"peak"]: path.unlink(missing_ok=True)
    subprocess.run(["sudo","sh","-c","sync; echo 3 >/proc/sys/vm/drop_caches"],check=True)
    subprocess.Popen([sys.executable,"-B",str(here),"sample"],start_new_session=True,stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    start.write_text(str(clock()))

def finish():
    t=clock()-float(start.read_text())
    assert os.environ["RESTORED"]=="true"
    assert shutil.which("tandoor")==os.environ["PROGRAM"]
    assert sha(Path(os.environ["PROGRAM"]).read_bytes())==Path("control/engine/tests/ci_actions.pin").read_text().strip().split(":")[1]
    actual,hits,misses,secs=build(True)
    expected=json.loads((root/"clean.json").read_text())
    assert hits
    for k,v in expected.items():
        assert v==actual[k], (k, len(v), len(actual[k]))
    expected_hits=root/"hits.json"
    if expected_hits.exists(): assert json.loads(expected_hits.read_text())==[hits,misses]
    else: expected_hits.write_text(json.dumps([hits,misses]))
    time.sleep(.25)
    row=dict(arm=os.environ["ARM"],setup=round(t,3),build=secs,total=round(t+secs,3),hits=len(hits),misses=misses,
             warnings=len(actual["warnings"]),memory=int((root/"peak").read_text()),apk=actual["apk"])
    print("RESULT",json.dumps(row))
    with (root/"rows").open("a") as out: print(json.dumps(row),file=out)

{"seed":seed,"uploaded":uploaded,"begin":begin,"finish":finish,"sample":sample}[sys.argv[1]]()
