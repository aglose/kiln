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

def build(offline):
    env = r.environment("tandoor")
    env.update(TANDOOR_CACHE="on")
    if offline:
        env["TANDOOR_SDK_ARRIVING"] = os.environ["TANDOOR_SDK_ARRIVING"]
    out, stats = r.measured(r.APP, env, r.command("tandoor", offline), "build")
    report = json.loads(out)
    assert report["ok"]
    hits = [s for s in report["steps"] if s["why"]=="restored from the action cache"]
    dex = [s for s in report["steps"] if s["step"].endswith(" dex") and not s["step"].startswith(":")]
    if offline:
        assert dex and all(s in hits for s in dex)
    return report, dict(**stats, dex=len(dex), hits=len(hits), misses=len(report["steps"])-len(hits))

def fingerprint(report):
    value = hashlib.sha256(json.dumps(report.get("warnings", []),sort_keys=True).encode())
    value.update(hashlib.sha256((r.APP/report["apk"]).read_bytes()).digest())
    for p in sorted((r.APP/".tandoor/debug").rglob("*")):
        if p.is_file() and (p.suffix==".class" or p.name in ("abi.jar", "stability-info.json")):
            value.update(str(p.relative_to(r.APP)).encode())
            value.update(hashlib.sha256(p.read_bytes()).digest())
    return value.hexdigest()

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
    assert fingerprint(report)==reference, "output or diagnostic mismatch"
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
orders = [["main","memfd","one"],["one","memfd","main"]] if app=="homesafe" else [["main"],["main"]]
for i,order in enumerate(orders):
    for mode in order:
        trial(mode,i+1)
r.reset_sdk()
r.wipe(r.RACE)
