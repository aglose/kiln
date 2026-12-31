"""Offline CI materialization screen. All application files stay on this runner."""
import hashlib, json, os, shutil, subprocess, sys, time, threading
from pathlib import Path
import clean_race as r
import sdk_packages_compare as compare

token = os.environ.pop("GH_TOKEN")
app = os.environ["APP"]
ndk = compare.SDK / "ndk/28.2.13676358"
base = Path("base/engine").absolute()
sdk = base / "sdk_packages.py"
seed = r.RACE/"seed.tar.zst"
key = r.RACE/"key"
commit, digest = (base/"tests/ci_actions.pin").read_text().strip().split(":")
clock = time.monotonic

def checked(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)

def build(offline,clean=False,engine="tandoor"):
    env = r.environment("tandoor")
    env.update(TANDOOR_CACHE="off" if clean else "on")
    if offline and not clean:
        env["TANDOOR_SDK_ARRIVING"] = os.environ["TANDOOR_SDK_ARRIVING"]
    out, stats = r.measured(r.APP, env, r.command("tandoor", offline, engine=engine), "build")
    report = json.loads(out)
    assert report["ok"] and report["signed"]
    hits = [s for s in report["steps"] if s["why"]=="restored from the action cache"]
    dex = [s for s in report["steps"] if s["step"].endswith(" dex") and not s["step"].startswith(":")]
    if offline and not clean:
        assert dex and all(s in hits for s in dex)
    return report, dict(**stats, dex=len(dex), hits=len(hits), misses=len(report["steps"])-len(hits))

def fingerprint(report):
    values={"warnings": report.get("warnings", []), "classes":{}, "entries":{}}
    value=lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
    apk=r.APP/report["apk"]
    values["apk"]=value(apk)
    from zipfile import ZipFile
    with ZipFile(apk) as z:
        for entry in z.infolist():
            values["entries"][entry.filename]=hashlib.sha256(z.read(entry)).hexdigest()
    for p in sorted((r.APP/".tandoor/debug").rglob("*")):
        if p.is_file() and (p.suffix in (".class",".kotlin_module") or p.name in ("abi.jar", "stability-info.json")):
            values["classes"][str(p.relative_to(r.APP))]=value(p)
    return values

def differences(ref, now, label):
    from collections import Counter
    print("PARITY",label,"apk",ref["apk"]==now["apk"],"warnings",len(ref["warnings"]),len(now["warnings"]),ref["warnings"]==now["warnings"])
    for k in ("entries","classes"):
        a,b=ref[k],now[k]
        diff=sorted(p for p in a.keys()|b.keys() if a.get(p)!=b.get(p))
        print(k,len(a),len(b),len(diff),diff[:6] if app=="kotlinconf" else "")
    def warnings(dic):
        return Counter(json.dumps(w,sort_keys=True) for w in dic["warnings"])
    a,b=warnings(ref),warnings(now)
    print("warning deltas",sum((a-b).values()),sum((b-a).values()))
    if app=="kotlinconf":
        for diff in (a-b,b-a):
            for msg in list(diff)[:2]:
                print(msg[:360])
    return ref==now

def trial(mode, pair):
    r.begin("tandoor", pair, "usual")
    if app=="homesafe" and ndk.exists():
        shutil.rmtree(ndk)
    (r.HOME/".android").mkdir()
    shutil.copyfile(key, r.HOME/".android/debug.keystore")
    stage = r.RACE/"tool"
    stage.mkdir()
    env = dict(os.environ, HOME=str(stage), TANDOOR_SDK_ARRIVING=str(stage/"packages"))
    os.environ["TANDOOR_SDK_ARRIVING"] = env["TANDOOR_SDK_ARRIVING"]
    script = stage/"sdk.py"
    src = sdk.read_text()
    if mode == "memfd":
        old = 'os.open(folder / "archive.zip", os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600)'
        assert old in src
        src = src.replace(old, 'os.memfd_create("sdk-archive")')
    if mode == "one":
        assert "CONNECTIONS = 4" in src
        src = src.replace("CONNECTIONS = 4", "CONNECTIONS = 1")
    script.write_text(src)
    r.settle()
    stop = threading.Event()
    free = [r.available()]
    def sample():
        while not stop.wait(.1): free.append(r.available())
    watcher = threading.Thread(target=sample, daemon=True)
    watcher.start()
    start = clock()
    checked(sys.executable, "-I", "-B", script, "--start", *r.SDK[app], env=env)
    proc = subprocess.Popen([sys.executable, "-I", "-B", base/"install_prebuilt.py", commit, "--sha256", digest, "--to", stage/"published"], env=dict(env, GH_TOKEN=token))
    t = clock()
    r.STORE.mkdir()
    checked("tar", "--use-compress-program=zstd -d", "-xf", seed, "-C", r.STORE)
    restore = clock()-t
    assert proc.wait(timeout=180)==0
    wait = clock()-t-restore
    assert b"tandoor build" in subprocess.run([stage/"published","help"], stdout=subprocess.PIPE,stderr=subprocess.STDOUT).stdout
    checked(sys.executable,"-I","-B",script,"--finish","--later","ndk;",env=env,stdout=subprocess.DEVNULL)
    setup = clock()-start
    report, stats = build(True)
    total = clock()-start
    stop.set()
    watcher.join()
    checked(sys.executable,"-I","-B",script,"--finish",env=env)
    result=fingerprint(report)
    checks.append(differences(reference,result,"seed-vs-restored"))
    if app=="kotlinconf":
        checks.append(differences(offline_ref,result,"offline-clean-vs-restored"))
        if rounds:
            checks.append(differences(rounds[-1],result,"restored-vs-restored"))
        rounds.append(result)
    if app=="homesafe":
        assert compare.tree(ndk)==original, "SDK content or mode changed"
    print("ROW",app,mode,pair,dict(setup=round(setup,3),restore=round(restore,3),verified_wait=round(wait,3),total=round(total,3),peak_mib=free[0]-min(free),**stats),flush=True)

print(r.cpu_model(),r.memory_total())
r.prepare()
r.fresh("tandoor")
checked(Path(os.environ["JAVA_HOME"])/"bin/keytool", "-genkeypair", "-keystore", key,"-storepass","android","-keypass","android","-alias","androiddebugkey","-storetype","JKS","-keyalg","RSA","-validity","10000","-dname","CN=Android Debug,O=Android,C=US")
(r.HOME/".android").mkdir(exist_ok=True)
shutil.copyfile(key,r.HOME/".android/debug.keystore")
report,stats=build(False)
reference=fingerprint(report)
original=compare.tree(ndk) if app=="homesafe" else None
checked("tar","--use-compress-program=zstd -T0","-cf",seed,"-C",r.STORE,"files","actions")
print("SEED",app,seed.stat().st_size,stats)
checks,rounds=[],[]
if app=="kotlinconf":
    r.fresh("tandoor")
    r.wipe(*(p for p in r.STORE.iterdir() if p.name!="files" and p.is_dir()))
    fresh,stats=build(True,True)
    print("CLEAN", stats)
    offline_ref=fingerprint(fresh)
    checks.append(differences(reference,offline_ref,"online-vs-offline-clean"))
    assert stats["hits"]==0 and stats["dex"]>0
    r.fresh("tandoor")
    local,stats=build(True,True)
    print("STORE",stats)
    assert stats["hits"]==0 and stats["dex"]==0
    checks.append(differences(reference,fingerprint(local),"seed-vs-store-only"))
    r.fresh("tandoor")
    r.wipe(*(p for p in r.STORE.iterdir() if p.name!="files" and p.is_dir()))
    control,stats=build(True,True,"main")
    print("MAIN",stats)
    assert stats["hits"]==0 and stats["dex"]>0
    checks.append(differences(reference,fingerprint(control),"candidate-vs-main-clean"))
orders = [["candidate"],["candidate"]]
for i,order in enumerate(orders):
    for mode in order:
        trial(mode,i+1)
r.reset_sdk()
r.wipe(r.RACE)

assert all(checks), "output or diagnostic mismatch"
