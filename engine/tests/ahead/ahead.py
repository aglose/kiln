"""How much of the build is Java warming up, and what code made ahead of time gives back. Only for hosted runners.

    ahead.py capture            build KotlinConf and keep every request that Tandoor sent to Java
    ahead.py ceiling            the same R8, Kotlin and lint work again and again in one JVM
    ahead.py aot                AOT caches of newer JDKs
    ahead.py native             R8 as a native image
"""
import json, os, re, shutil, subprocess, sys, time
from collections import Counter
from hashlib import sha256
from pathlib import Path
from threading import Thread

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
RACE = Path("/home/runner/race")
REC = RACE / "recorded"
WORK = Path("/home/runner/ahead")
JAVA21 = Path(os.environ["JAVA_HOME"])
RESULTS, FIRST = [], {}


def say(**row):
    RESULTS.append(row)
    print(json.dumps(row), flush=True)
    Path("ahead.json").write_text(json.dumps(RESULTS, indent=1))


# ---- capture

WRAPPER = """#!/bin/bash
real=%s/bin/java
name=$(date +%%s%%N)-$$
printf '%%s\\0' "$@" > "%s/$name.args"
pwd > "%s/$name.cwd"
for a in "$@"; do if [[ $a == tandoor.Worker ]]; then tee "%s/$name.requests" | "$real" "$@"; exit; fi; done
exec "$real" "$@"
"""


def capture():
    import clean_race as race
    os.environ.update(APP="kotlinconf", CASE="optimized")
    race.prepare()
    jdk = RACE / "jdk"
    (jdk / "bin").mkdir(parents=True)
    for f in JAVA21.iterdir():
        if f.name != "bin":
            (jdk / f.name).symlink_to(f)
    for f in (JAVA21 / "bin").iterdir():
        if f.name != "java":
            (jdk / "bin" / f.name).symlink_to(f)
    for case in ("optimized", "debug", "lint"):
        folder = REC / case
        folder.mkdir(parents=True)
        java = jdk / "bin/java"
        java.write_text(WRAPPER % (JAVA21, *[folder] * 3))
        java.chmod(0o755)
        os.environ["CASE"] = case
        race.APP = RACE / f"app-{case}"
        race.APP.mkdir()
        subprocess.run(["tar", "-xf", RACE / "tandoor.tar", "-C", race.APP], check=True)
        env = dict(race.environment("tandoor"), JAVA_HOME=str(jdk))
        out = race.run(race.APP, env, race.command("tandoor", False), case)
        steps = [[s["step"], round(s["start"], 2), round(s["seconds"], 2)] for s in json.loads(out).get("steps", ())]
        (folder / "steps.json").write_text(json.dumps(steps))
        print(case, sorted(steps, key=lambda s: -s[2])[:8], [f.name for f in folder.iterdir()], flush=True)
    # The folder as it is, with absolute paths, is what later jobs unpack.
    subprocess.run(["tar", "--zstd", "-cf", "recorded.tar.zst", "--exclude=race/source", "--exclude=race/verify", "--exclude=race/*.tar",
                    "-C", "/home/runner", "race"], check=True)


# ---- replay

def requests(file):
    """The messages of a recorded conversation, as lists of name and value lines."""
    text = file.read_text()
    return [[line.split("\t", 1) for line in m.split("\n") if line] for m in text.split("\n\n") if m.strip()]


def value(message, name):
    return next((v for k, v in message if k == name), None)


def shrink(case="optimized"):
    for f in sorted((REC / case).glob("*.requests")):
        for m in requests(f):
            if value(m, "step") == "shrink":
                return f.with_suffix(".args").read_bytes().decode().split("\0")[:-1], m
    raise SystemExit("no shrink was recorded")


KIND = (("C1", "C1"), ("C2", "C2"), ("GC", "GC"), ("ParGC", "GC"), ("G1", "GC"), ("VM", "VM"))


def threads(pid):
    found = {}
    for t in Path(f"/proc/{pid}/task").glob("*"):
        try:
            s = (t / "stat").read_text()
        except OSError:
            continue
        name, f = s[s.index("(") + 1:s.rindex(")")], s[s.rindex(")") + 2:].split()
        found[t.name] = next((k for p, k in KIND if name.startswith(p)), "work"), (int(f[11]) + int(f[12])) / 100
    return found


class Watch(Thread):
    """Processor time of each kind of thread. Compiler threads may end early, so the last value of each is kept."""
    def __init__(self, pid):
        super().__init__(daemon=True)
        self.pid, self.seen, self.go = pid, {}, True
        self.start()

    def run(self):
        while self.go:
            self.look()
            time.sleep(0.2)

    def look(self):
        self.seen.update(threads(self.pid))

    def sums(self):
        self.look()
        c = Counter()
        for kind, t in self.seen.values():
            c[kind] += t
        return {k: round(v, 1) for k, v in sorted(c.items())}


def outputs(message):
    """One digest over everything that R8 wrote."""
    rows = []
    for name in ("out", "reports", "profileOut", "resOut", "javaOut"):
        v = value(message, name)
        if v and Path(v).exists():
            p = Path(v)
            for f in sorted(p.rglob("*")) if p.is_dir() else [p]:
                if f.is_file() and not f.name.endswith(".args"):
                    rows.append((name, str(f.relative_to(p)), sha256(b"\n".join(sorted(f.read_bytes().split(b"\n"))) if f.name == "seeds.txt" else f.read_bytes()).hexdigest()))
    # Tandoor sorts seeds.txt itself, whose order R8's threads make.
    first = FIRST or FIRST.update({r[:2]: r[2] for r in rows}) or FIRST
    if changed := [r[1] for r in rows if first.get(r[:2]) != r[2]]:
        print("DIFFERENT", changed[:9], flush=True)
    return sha256(repr(rows).encode()).hexdigest()[:16], len(rows)


def wipe(message, *names):
    for n in names:
        v = value(message, n)
        if v and Path(v).exists():
            shutil.rmtree(v) if Path(v).is_dir() else Path(v).unlink()


def worker(args, rounds, before=None, java=JAVA21, cwd=RACE):
    """Sends each round of messages one by one and gives back the seconds of each, with processor time by kind of thread."""
    log = open(WORK / "worker.log", "wb")
    p = subprocess.Popen([str(java / "bin/java"), *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, cwd=cwd)
    watch, rows, last = Watch(p.pid), [], Counter()
    for messages in rounds:
        start = time.monotonic()
        for m in messages:
            if before:
                before(m)
            p.stdin.write(("".join(f"{k}\t{v}\n" for k, v in m) + "\n").encode())
            p.stdin.flush()
            answer = []
            while (line := p.stdout.readline().decode()) not in ("\n", ""):
                answer.append(line)
            if "ok\ttrue\n" not in answer:
                raise SystemExit("a step failed: " + "".join(answer)[-3000:])
        took, now = time.monotonic() - start, Counter(watch.sums())
        rows.append(dict(seconds=round(took, 2), cpu={k: round(now[k] - last[k], 1) for k in sorted(now)}))
        last = now
    watch.go = False
    p.stdin.close()
    p.wait()
    return rows


def ceiling():
    args, m = shrink()
    for name, change in (("today", args), ("Java's own inlining", [a for a in args if "FreqInlineSize" not in a])):
        rows = worker(change, [[m]] * (5 if name == "today" else 3))
        say(what="R8", setting=name, rounds=rows, outputs=outputs(m))
    for case in ("debug",):
        file = max((REC / case).glob("*.requests"), key=lambda f: f.stat().st_size)
        args = file.with_suffix(".args").read_bytes().decode().split("\0")[:-1]
        jobs = requests(file)
        kotlin = [m for m in jobs if value(m, "step") == "kotlin"]
        dexes = [m for m in jobs if value(m, "step") == "dex"]
        print(Counter(value(m, "step") for m in jobs), flush=True)
        c2 = [a for a in args if a != "-XX:TieredStopAtLevel=1"]
        for name, change in (("C1 only, today", args), ("C2", c2), ("C2, inline limit 40", [*c2[:-3], "-XX:FreqInlineSize=40", *c2[-3:]])):
            say(what="Kotlin", setting=name, rounds=worker(change, [kotlin] * 5, lambda m: wipe(m, "out", "ic", "names")))
            if dexes:
                say(what="D8", setting=name, rounds=worker(change, [dexes] * 4, lambda m: wipe(m, "out", "state")))
    lint()


def lint():
    for f in sorted((REC / "lint").glob("*.args")):
        args = f.read_bytes().decode().split("\0")[:-1]
        at = next((i for i, a in enumerate(args) if a.endswith("LintJobs.java")), None)
        if at is None:
            continue
        cwd, jobs = f.with_suffix(".cwd").read_text().strip(), args[at + 2:]
        # The same report in one lane, once, twice and four times: what the next ones take is the warm time.
        for n in (1, 2, 4):
            start = time.monotonic()
            # Lint ends when its input does, so that stays open.
            log = open(WORK / "lint.log", "w+b")
            p = subprocess.Popen([JAVA21 / "bin/java", *args[:at + 1], "1", *jobs * n], cwd=cwd, stdin=subprocess.PIPE, stdout=log, stderr=log)
            watch = Watch(p.pid)
            code = p.wait()
            watch.go = False
            log.seek(0)
            say(what="lint", setting=f"{len(jobs)} reports, {n} times", seconds=round(time.monotonic() - start, 2), code=code, cpu=watch.sums(), text=log.read()[-300:].decode(errors="replace"))
        return
    print("no lint process was recorded", [f.name for f in (REC / "lint").iterdir()])


# ---- R8 on the ordinary class path

def tools():
    """Tandoor's Java part as a jar, with the class that runs a request, and R8's jars."""
    args, m = shrink()
    part = args[args.index("-cp") + 1].split(":")[0]
    classes, jar = WORK / "classes", WORK / "direct.jar"
    if not jar.exists():
        jars = [v for k, v in m if k == "d8"]
        subprocess.run([JAVA21 / "bin/javac", "--release", "17", "-nowarn", "-d", classes, "-cp", ":".join([part, *jars]), HERE / "Direct.java"], check=True)
        for name in ("Direct", "Worker", "Tools", "ClassFiles", "R8Tool", "D8Tool"):
            for f in Path(part, "tandoor").glob(f"{name}*.class"):
                shutil.copy(f, classes / "tandoor")
        subprocess.run([JAVA21 / "bin/jar", "cf", jar, "-C", classes, "."], check=True)
    request = WORK / "request"
    request.write_text("".join(f"{k}\t{v}\n" for k, v in m) + "\n")
    options = [a for a in args[:args.index("-cp")]]
    return ":".join([str(jar), *(v for k, v in m if k == "d8")]), options, request, m


def timed(name, command, message, rounds=1, **more):
    wipe(message, "out")
    start = time.monotonic()
    out = open(WORK / "out.log", "w+b")
    p = subprocess.Popen(list(map(str, command)), stdout=out, stderr=out, cwd=WORK)
    watch = Watch(p.pid)
    _, status, usage = os.wait4(p.pid, 0)
    p.returncode = os.waitstatus_to_exitcode(status)
    took = time.monotonic() - start
    watch.go = False
    out.seek(0)
    text = out.read().decode(errors="replace")
    inner = [int(x) / 1000 for x in re.findall(r"^ROUND (\d+)", text, re.M)]
    noise = [l for l in text.split("\n") if l and not l.startswith("ROUND")][:12]
    say(what="R8 direct", setting=name, seconds=round(took, 2), rounds=inner, cpu=watch.sums(), user=round(usage.ru_utime, 1), system=round(usage.ru_stime, 1),
        rss_mib=usage.ru_maxrss // 1024, code=p.returncode, outputs=outputs(message), text=noise, **more)
    return p.returncode == 0


def download(url, name):
    to = WORK / name
    if not to.exists():
        to.mkdir(parents=True)
        subprocess.run(f"curl -fsSL --retry 3 '{url}' | tar -xz --strip-components=1 -C '{to}'", shell=True, check=True)
    return to


def adoptium(version):
    return f"https://api.adoptium.net/v3/binary/latest/{version}/ga/linux/x64/jdk/hotspot/normal/eclipse"


def aot():
    cp, options, request, m = tools()
    plain = [o for o in options if not o.startswith("--add-exports") and "illegal" not in o]
    run = ["-cp", cp, "tandoor.Direct", request, "1"]
    homes = {"21": JAVA21, "25": download(adoptium(25), "jdk25"), "27": download(adoptium(27), "jdk27"),
             "28-ea": download("https://download.java.net/java/early_access/jdk28/29/GPL/openjdk-28-ea+29_linux-x64_bin.tar.gz", "jdk28")}
    g1 = [("-XX:+UseG1GC" if o == "-XX:+UseParallelGC" else o) for o in plain]
    code = ["-XX:+UnlockDiagnosticVMOptions", "-XX:+AOTCodeCaching", "-XX:+AOTAdapterCaching", "-XX:+AOTStubCaching"]
    plans = [("21", plain, []), ("25", plain, []), ("27", plain, []), ("28-ea", plain, []), ("28-ea G1", g1, [])]
    made = {}
    for name, opts, extra in [("25", plain, []), ("27", plain, []), ("28-ea", plain, []), ("28-ea code", plain, code), ("28-ea G1 code", g1, code)]:
        java, cache = homes[name.split()[0]] / "bin/java", WORK / f"{name.replace(' ', '-')}.aot"
        if timed(f"{name}, training", [java, *opts, *extra, f"-XX:AOTCacheOutput={cache}", *run], m) and cache.exists():
            say(what="cache", setting=name, mb=round(cache.stat().st_size / 1e6, 1), zstd_mb=round(int(subprocess.run(f"zstd -q -c {cache} | wc -c", shell=True, capture_output=True).stdout) / 1e6, 1))
            made[name] = (java, opts, [*extra, f"-XX:AOTCache={cache}", "-Xlog:aot"])
    for again in range(2):
        for name, opts, extra in plans:
            timed(f"JDK {name}, no cache", [homes[name.split()[0]] / "bin/java", *opts, *extra, *run], m)
        for name, (java, opts, extra) in made.items():
            timed(f"JDK {name}, cache", [java, *opts, *extra, *run], m)


# ---- a warm JVM, saved and brought back

ZULU = {"21": "https://cdn.azul.com/zulu/bin/zulu21.54.203-ca-crac-jdk21.0.13.1.1-linux_x64.tar.gz",
        "25": "https://cdn.azul.com/zulu/bin/zulu25.38.203-ca-crac-jdk25.0.5.1.1-linux_x64.tar.gz"}
IMAGES = Path("/home/runner/images")


def restore(name, folder, java, message, request):
    """Unpacks an image, brings the process back and lets it do one request. The time holds all of that but the download."""
    (WORK / "next").write_text(str(request))
    start, image = time.monotonic(), Path("/dev/shm/image")
    shutil.rmtree(image, ignore_errors=True)
    image.mkdir()
    shutil.copy(folder / "engine", image)
    subprocess.run(["zstd", "-q", "-d", "-T0", folder / "core.img.zst", "-o", image / "core.img"], check=True)
    unpacked = time.monotonic() - start
    ok = timed(name, [java, f"-XX:CRaCRestoreFrom={image}"], message, unpack=round(unpacked, 2))
    shutil.rmtree(image)
    return ok


def crac():
    """Warms R8 on KotlinConf, saves the process, and brings it back on this machine. The images go to other machines as artifacts."""
    sys.path.insert(0, str(HERE.parents[2]))
    from tandoorlib import warm
    cp, options, request, m = tools()
    plain = [o for o in options if not o.startswith("--add-exports")]
    IMAGES.mkdir(exist_ok=True)
    for version, url in ZULU.items():
        home = download(url, f"zulu{version}")
        java = home / "bin/java"
        for f in home.rglob("criu*"):
            print(f, oct(f.stat().st_mode), flush=True)
        clean = {k: os.environ[k] for k in ("PATH", "HOME", "LANG") if k in os.environ}
        for cpu in (("common", "native") if version == "21" else ("common",)):
            image, to = WORK / "image", IMAGES / f"{version}-{cpu}"
            shutil.rmtree(image, ignore_errors=True)
            to.mkdir()
            features = [f"-XX:CPUFeatures={warm._cpu(home, clean)}", "-XX:UseAVX=2"] if cpu == "common" else []
            (WORK / "next").write_text(str(request))
            start = time.monotonic()
            r = subprocess.run(list(map(str, [java, *plain, *features, f"-Djdk.crac.resource-policies={HERE.parents[2] / 'warm/policies.yaml'}", f"-XX:CRaCCheckpointTo={image}",
                               "-cp", cp, "tandoor.Direct", request, "8", WORK / "next"])), env=dict(clean, GLIBC_TUNABLES=warm.GLIBC), capture_output=True, text=True, cwd=WORK)
            rounds = [int(x) / 1000 for x in re.findall(r"^ROUND (\d+)", r.stdout, re.M)]
            img = image / "core.img"
            why = "no image" if not img.exists() else warm._portable(img) if cpu == "common" else None
            say(what="saved", setting=f"Zulu {version} {cpu}", seconds=round(time.monotonic() - start, 1), rounds=rounds, code=r.returncode, features=features, why=why,
                mb=round(img.stat().st_size / 1e6) if img.exists() else None, text=(r.stdout + r.stderr)[-900:] if why else "")
            if not img.exists():
                continue
            if why:
                print("not portable:", why, flush=True)
            shutil.copy(image / "engine", to) if (image / "engine").exists() else None
            print([(f.name, f.stat().st_size) for f in image.iterdir()], flush=True)
            subprocess.run(["zstd", "-q", "-10", "-T0", img, "-o", to / "core.img.zst"], check=True)
            say(what="packed", setting=f"Zulu {version} {cpu}", mb=round((to / "core.img.zst").stat().st_size / 1e6, 1))
    back()


def back():
    """Brings back the images that this machine has, next to an ordinary run."""
    cp, options, request, m = tools()
    plain = [o for o in options if not o.startswith("--add-exports")]
    homes = {v: download(url, f"zulu{v}") for v, url in ZULU.items()}
    for again in range(2):
        timed("JDK 21, direct", [JAVA21 / "bin/java", *plain, "-cp", cp, "tandoor.Direct", request, "1"], m)
        for folder in sorted(IMAGES.iterdir()):
            restore(f"warm {folder.name}", folder, homes[folder.name.split("-")[0]] / "bin/java", m, request)


# ---- native image

def native():
    cp, options, request, m = tools()
    plain = [o for o in options if not o.startswith("--add-exports")]
    run = ["-cp", cp, "tandoor.Direct", request, "1"]
    homes = {"ce": download("https://github.com/graalvm/graalvm-ce-builds/releases/download/graal-25.6.5.1/graalvm-community-jdk-25i6-25.0.5.1_linux-x64_bin.tar.gz", "ce"),
             "oracle": download("https://download.oracle.com/graalvm/25/latest/graalvm-jdk-25_linux-x64_bin.tar.gz", "oracle")}
    config = WORK / "config"
    for name, home in homes.items():
        r = subprocess.run([home / "bin/native-image", "--expert-options-all"], capture_output=True, text=True)
        print(name, [l.strip()[:160] for l in r.stdout.split("\n") if re.search("gc=|SupportedGCs|Parallel.*GC|--pgo", l)][:20], flush=True)
    timed("tracing agent", [homes["ce"] / "bin/java", f"-agentlib:native-image-agent=config-output-dir={config}", *plain, *run], m)
    print(subprocess.run([homes["oracle"] / "bin/native-image", "--version"], capture_output=True, text=True).stdout, flush=True)

    def build(name, home, *flags):
        start, exe = time.monotonic(), WORK / name
        r = subprocess.run(list(map(str, [homes[home] / "bin/native-image", "-cp", cp, "--no-fallback", "-H:+UnlockExperimentalVMOptions", f"-H:ConfigurationFileDirectories={config}", "-march=x86-64-v3", *flags, "-o", exe, "tandoor.Direct"])), capture_output=True, text=True, cwd=WORK)
        tail = (r.stdout + r.stderr)[-1500:] if r.returncode else re.findall(r"Peak RSS[^\n]*", r.stdout)
        say(what="image", setting=name, seconds=round(time.monotonic() - start, 1), code=r.returncode, mb=round(exe.stat().st_size / 1e6, 1) if exe.exists() else None, text=tail)
        return exe if r.returncode == 0 else None
    made = {"ce serial": (build("ce-serial", "ce", "-O3"), ["-Xmx6g", "-Xss8m"])}
    made["oracle serial"] = (build("oracle-serial", "oracle", "-O3"), ["-Xmx6g", "-Xss8m"])
    made["oracle G1"] = (build("oracle-g1", "oracle", "-O3", "--gc=G1"), ["-Xmx6g", "-Xss8m"])
    training = build("oracle-train", "oracle", "--gc=G1", "--pgo-instrument")
    if training:
        profile = WORK / "r8.iprof"
        timed("instrumented", [training, "-Xmx6g", "-Xss8m", f"-XX:ProfilesDumpFile={profile}", request, "1"], m)
        if profile.exists():
            made["oracle G1 PGO"] = (build("oracle-g1-pgo", "oracle", "-O3", "--gc=G1", f"--pgo={profile}"), ["-Xmx6g", "-Xss8m"])
            made["oracle serial PGO"] = (build("oracle-serial-pgo", "oracle", "-O3", f"--pgo={profile}"), ["-Xmx6g", "-Xss8m"])
    for again in range(2):
        timed("JDK 21, direct", [JAVA21 / "bin/java", *plain, *run], m)
        for name, (exe, opts) in made.items():
            if exe:
                timed(name, [exe, *opts, request, "1"], m)


if __name__ == "__main__":
    WORK.mkdir(exist_ok=True)
    print(next(l for l in Path("/proc/cpuinfo").read_text().splitlines() if l.startswith("model name")), os.cpu_count(), flush=True)
    globals()[sys.argv[1]]()
