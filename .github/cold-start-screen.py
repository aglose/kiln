"""One-runner screen of disk costs during verified engine setup. No saved outputs."""
import hashlib, json, os, shutil, subprocess, sys, tempfile, threading, time
from pathlib import Path

engine = Path.cwd() / "engine"
sys.path.insert(0, str(engine))
import install_prebuilt as install
token = os.environ.pop("GH_TOKEN")
commit, digest = (engine / "tests/ci_actions.pin").read_text().strip().split(":")
sdk = engine / "sdk_packages.py"
gh = Path(shutil.which("gh"))
jar = Path(os.environ["ANDROID_HOME"]) / "platforms/android-36/android.jar"
run = lambda *args, **kwargs: subprocess.run(args, check=True, **kwargs)
clock = time.monotonic

def drop():
    run("sudo", "sh", "-c", "sync; echo 3 >/proc/sys/vm/drop_caches")

def read(p):
    start = clock()
    with p.open("rb") as f:
        while f.read(1024*1024):
            pass
    print("read", p.name, p.stat().st_size, round(clock()-start, 3))

def mem():
    return int(next(x.split()[1] for x in Path("/proc/meminfo").read_text().splitlines() if x.startswith("MemAvailable:"))) // 1024

original = install.attest
def timed(binary, commit):
    times["download"] = clock()-t
    start = clock()
    os.environ["GH_TOKEN"] = token
    try:
        original(binary, commit)
    finally:
        del os.environ["GH_TOKEN"]
    times["attest"] = clock()-start

install.attest = timed
print(next(x for x in Path("/proc/cpuinfo").read_text().splitlines() if x.startswith("model name")))
for p in gh, jar:
    drop()
    read(p)
for i in range(2):
    drop()
    for _ in range(2):
        t = clock()
        run("gh", "--version", stdout=subprocess.DEVNULL)
        print("gh version", round(clock()-t, 3))
    drop()
    t = clock()
    run("gh", "attestation", "trusted-root", "--verify-only", env=dict(os.environ, GH_TOKEN=token))
    print("trusted-root", round(clock()-t, 3))

def trial(mode, root):
    global t, times
    os.environ.update(HOME=str(root), GRADLE_USER_HOME=str(root/"gradle"), TANDOOR_STORE=str(root/"store"),
                      TANDOOR_CACHE="off", TANDOOR_SDK_ARRIVING=str(root / "packages"), TANDOOR_STRICT_IMPORT="1")
    app = root/"example"
    shutil.copytree(engine/"example", app)
    (root/".android").mkdir()
    shutil.copy(key, root/".android/debug.keystore")
    drop()
    base = mem()
    samples = [base]
    done = threading.Event()
    def watch():
        while not done.wait(.1):
            samples.append(mem())
    thread = threading.Thread(target=watch, daemon=True)
    thread.start()
    start = clock()
    if mode == "ahead":
        reader = threading.Thread(target=lambda: (read(gh), read(jar)))
        reader.start()
    run(sys.executable, "-I", "-B", sdk, "--start", "platforms;android-36", "build-tools;36.0.0")
    t, times = clock(), {}
    binary = root / "bin/tandoor"
    assert install.install(commit, digest, binary) == 0
    if mode == "ahead":
        reader.join()
    assert b"tandoor build" in subprocess.run([binary, "help"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout
    run(sys.executable, "-I", "-B", sdk, "--finish")
    times["setup"] = clock()-start
    t = clock()
    build = run(binary, "build", ":app", "--variant", "debug", "--once", "--locked", "--json", cwd=app, stdout=subprocess.PIPE)
    times["build"] = clock()-t
    times["total"] = clock()-start
    done.set()
    thread.join()
    report = json.loads(build.stdout)
    result = hashlib.sha256((app / report["apk"]).read_bytes()).hexdigest(), report.get("warnings")
    print("TIMES", mode, {k:round(v,3) for k,v in times.items()}, "mem", base-min(samples), "sha", result[0])
    return result

with tempfile.TemporaryDirectory() as tmp:
    key = Path(tmp)/"debug.keystore"
    run("keytool", "-genkeypair", "-keystore", key, "-alias", "androiddebugkey", "-storepass", "android",
        "-keypass", "android", "-dname", "CN=Android Debug,O=Android,C=US", "-keyalg", "RSA", "-validity", "10000")
    reference = None
    for mode in ["base", "ahead", "ahead", "base", "base", "ahead"]:
        with tempfile.TemporaryDirectory(dir=tmp) as root:
            result = trial(mode, Path(root))
            if reference is None:
                reference = result
            assert result == reference
