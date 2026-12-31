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


def fake_jdk(root):
    """JAVA21 with another `java`, which writes down what it is asked."""
    jdk = root / "jdk"
    (jdk / "bin").mkdir(parents=True)
    for f in JAVA21.iterdir():
        if f.name != "bin":
            (jdk / f.name).symlink_to(f)
    for f in (JAVA21 / "bin").iterdir():
        if f.name != "java":
            (jdk / "bin" / f.name).symlink_to(f)
    return jdk


def record(race, root, jdk, case):
    folder = root / "recorded" / case
    folder.mkdir(parents=True)
    java = jdk / "bin/java"
    java.write_text(WRAPPER % (JAVA21, *[folder] * 3))
    java.chmod(0o755)
    os.environ["CASE"] = case
    race.APP = root / f"app-{case}"
    race.APP.mkdir()
    subprocess.run(["tar", "-xf", root / "tandoor.tar", "-C", race.APP], check=True)
    env = dict(race.environment("tandoor"), JAVA_HOME=str(jdk))
    out = race.run(race.APP, env, race.command("tandoor", False), case)
    steps = [[s["step"], round(s["start"], 2), round(s["seconds"], 2)] for s in json.loads(out).get("steps", ())]
    (folder / "steps.json").write_text(json.dumps(steps))
    print(case, sorted(steps, key=lambda s: -s[2])[:8], flush=True)


def capture():
    import clean_race as race
    os.environ.update(APP="kotlinconf", CASE="optimized")
    race.prepare()
    jdk = fake_jdk(RACE)
    for case in ("optimized", "debug", "lint"):
        record(race, RACE, jdk, case)
    # The folder as it is, with absolute paths, is what later jobs unpack.
    subprocess.run(["tar", "--zstd", "-cf", "recorded.tar.zst", "--exclude=race/source", "--exclude=race/verify", "--exclude=race/*.tar",
                    "-C", "/home/runner", "race"], check=True)


# ---- replay

HS = Path("/home/runner/hs")


def capture_homesafe():
    """HomeSafe's requests, for this job only: its sources and classes stay on the runner and out of the log."""
    import clean_race as race
    race.RACE = HS
    race.HOME, race.STORE, race.NOTHING, race.OUT = (HS / n for n in ("home", "store", "nothing", "out"))
    os.environ.update(APP="homesafe", CASE="optimized")
    race.prepare()
    jdk = fake_jdk(HS)
    for case in ("optimized", "debug"):
        record(race, HS, jdk, case)


def requests(file):
    """The messages of a recorded conversation, as lists of name and value lines."""
    text = file.read_text()
    return [[line.split("\t", 1) for line in m.split("\n") if line] for m in text.split("\n\n") if m.strip()]


def value(message, name):
    return next((v for k, v in message if k == name), None)


def shrink(case="optimized", root=RACE):
    for f in sorted((root / "recorded" / case).glob("*.requests")):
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
                if f.is_file() and f.name != "resources.txt":
                    rows.append((name, str(f.relative_to(p)), sha256(b"\n".join(sorted(f.read_bytes().split(b"\n"))) if f.name == "seeds.txt" else f.read_bytes()).hexdigest()))
    # R8's threads make the order of both. Tandoor sorts seeds.txt itself. resources.txt differs between any two runs (../../CI.md) and is left out.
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
        start, each = time.monotonic(), []
        for m in messages:
            each.append(time.monotonic())
            if before:
                before(m)
            p.stdin.write(("".join(f"{k}\t{v}\n" for k, v in m) + "\n").encode())
            p.stdin.flush()
            answer = []
            while (line := p.stdout.readline().decode()) not in ("\n", ""):
                answer.append(line)
            if "ok\ttrue\n" not in answer:
                raise SystemExit("a step failed" + ("" if HS.exists() else ": " + "".join(answer)[-3000:]))
        took, now = time.monotonic() - start, Counter(watch.sums())
        ends = [*each[1:], time.monotonic()]
        rows.append(dict(seconds=round(took, 2), steps=[round(b - a, 1) for a, b in zip(each, ends)] if len(each) < 40 else None, cpu={k: round(now[k] - last[k], 1) for k in sorted(now)}))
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


def with_tools(m, of, names):
    """The same work with the tools of another request."""
    return [x for x in of if x[0] in names] + [x for x in m if x[0] not in names]


def cross():
    """R8 of HomeSafe: cold, warm from its own runs, and warm from KotlinConf's only. And the other way round."""
    capture_homesafe()
    args, theirs = shrink(root=HS)
    _, ours = shrink()
    if [v for k, v in theirs if k == "d8"] != [v for k, v in ours if k == "d8"]:
        print("the two apps use other versions of R8:", *(sorted({Path(v).name for k, v in m if k == "d8" and "builder" in v}) for m in (theirs, ours)), flush=True)
        ours = with_tools(ours, theirs, {"d8"})
    say(what="R8 ceiling", app="homesafe", rounds=worker(args, [[theirs]] * 4), outputs=outputs(theirs)[0])
    FIRST.clear()
    for n in (4, 10):
        say(what="R8 trained on kotlinconf", times=n, app="homesafe", rounds=worker(args, [[ours]] * n + [[theirs]] * 2), outputs=outputs(theirs)[0])
        FIRST.clear()
    say(what="R8 trained on homesafe", app="kotlinconf", rounds=worker(args, [[theirs]] * 3 + [[ours]] * 2), outputs=outputs(ours)[0])
    FIRST.clear()
    say(what="R8 cold", app="kotlinconf", rounds=worker(args, [[ours]]), outputs=outputs(ours)[0])
    FIRST.clear()
    cross_cache(ours, theirs)


def cross_cache(ours, theirs):
    cp, options, request, _ = tools(HS)
    plain = [o for o in options if not o.startswith("--add-exports")]
    files = {}
    for name, m in (("kotlinconf", ours), ("homesafe", theirs)):
        files[name] = WORK / f"request-{name}", m
        files[name][0].write_text("".join(f"{k}\t{v}\n" for k, v in m) + "\n")
    homes = {"25": download(adoptium(25), "jdk25"), "27": download(adoptium(27), "jdk27")}
    for v, home in homes.items():
        file, m = files["kotlinconf"]
        timed(f"JDK {v} training on kotlinconf", [home / "bin/java", *plain, f"-XX:AOTCacheOutput={WORK / v}.aot", "-cp", cp, "tandoor.Direct", file, "1"], m)
    FIRST.clear()
    file, m = files["homesafe"]
    for again in range(2):
        timed("homesafe, JDK 21", [JAVA21 / "bin/java", *plain, "-cp", cp, "tandoor.Direct", file, "1"], m)
        for v, home in homes.items():
            timed(f"homesafe, JDK {v} with kotlinconf's cache", [home / "bin/java", *plain, f"-XX:AOTCache={WORK / v}.aot", "-cp", cp, "tandoor.Direct", file, "1"], m)


def names_in(jar):
    from zipfile import ZipFile
    with ZipFile(jar) as z:
        return {i.filename: i.file_size for i in z.infolist() if i.filename.endswith(".class") and not i.filename.startswith("META-INF/")}


def program(m):
    """Bytes of all class files that R8 gets as the program."""
    total = 0
    for k, v in m:
        if k in ("app", "in", "lib"):
            total += sum(f.stat().st_size for f in Path(v).rglob("*.class")) if Path(v).is_dir() else sum(names_in(v).values())
    return total


def between(ours, theirs, share):
    """KotlinConf with a share of HomeSafe's other libraries, all of it kept, so that R8 gets work between that of the two apps."""
    have, m = set(), list(ours)
    for k, v in ours:
        if k in ("app", "in", "lib"):
            have |= {str(f.relative_to(v)) for f in Path(v).rglob("*.class")} if Path(v).is_dir() else set(names_in(v))
    more = []
    for k, v in theirs:
        if k == "lib" and Path(v).is_file() and (found := names_in(v)) and not have & set(found):
            more.append((sum(found.values()), v, found))
            have |= set(found)
    more.sort(key=lambda x: (-x[0], x[1]))
    want, got, packages = share * sum(x[0] for x in more), 0, set()
    for size, v, found in more:
        if got + size <= want:
            got += size
            m.append(["lib", v])
            packages |= {n.rsplit("/", 1)[0].replace("/", ".") for n in found if "/" in n}
    return m + [["rule", "-ignorewarnings"], *(["rule", f"-keep,allowoptimization,allowobfuscation class {p}.* {{ *; }}"] for p in sorted(packages))]


def jit():
    """When R8 is better off without Java's thorough compiler, or with less of it. Always a new process, as in a build."""
    capture_homesafe()
    args, theirs = shrink(root=HS)
    _, ours = shrink()
    ours = with_tools(ours, theirs, {"d8"})
    later = lambda n: [*args[:args.index("-cp")], f"-XX:Tier4InvocationThreshold={5000 * n}", f"-XX:Tier4MinInvocationThreshold={600 * n}", f"-XX:Tier4CompileThreshold={15000 * n}",
                       f"-XX:Tier4BackEdgeThreshold={40000 * n}", *args[args.index("-cp"):]]
    settings = {"today": args, "C1 only": [("-XX:TieredStopAtLevel=1" if "FreqInlineSize" in a else a) for a in args], "tier 4 x4": later(4), "tier 4 x16": later(16)}
    apps = {"kotlinconf": ours, "kotlinconf and 25%": between(ours, theirs, 0.25), "kotlinconf and 60%": between(ours, theirs, 0.6), "homesafe": theirs}
    for app, m in apps.items():
        print("SIZE", app, program(m), "bytes of classes", flush=True)
    for order in (list(settings), list(settings)[::-1]):
        for app, m in apps.items():
            FIRST.clear()
            for name in order:
                try:
                    say(what="R8 jit", app=app, setting=name, rounds=worker(settings[name], [[m]]), outputs=outputs(m)[0], mb=round(program(m) / 1e6, 1))
                except SystemExit as e:
                    say(what="R8 jit", app=app, setting=name, text=str(e))


def biggest(root, case):
    """The conversation with most requests is that of the compilers."""
    file = max((root / "recorded" / case).glob("*.requests"), key=lambda f: f.stat().st_size)
    return file.with_suffix(".args").read_bytes().decode().split("\0")[:-1], [m for m in requests(file) if value(m, "step") == "kotlin"]


def kotlin():
    """The clean Kotlin chain of HomeSafe's debug build, one step after another: cold, warm from itself, and warm from KotlinConf only."""
    capture_homesafe()
    args, theirs = biggest(HS, "debug")
    _, ours = biggest(RACE, "debug")
    fresh = lambda m: wipe(m, "out", "ic", "names")
    names = {"compiler", "plugin", "child-plugin", "base"}
    groups, seen = [], set()
    for m in theirs:
        key = tuple(v for k, v in m if k in names)
        if key not in seen:
            seen.add(key)
            groups.append(m)
    print("Kotlin steps:", ["/".join(Path(value(m, "out")).parts[-4:]) for m in theirs], "sets of tools:", len(groups), flush=True)
    c2 = [a for a in args if a != "-XX:TieredStopAtLevel=1"]
    at = c2.index("-cp")
    settings = {"C1, as today": args, "C2, inline limit 40": [*c2[:at], "-XX:FreqInlineSize=40", *c2[at:]]}
    for name, opts in settings.items():
        say(what="Kotlin ceiling", setting=name, rounds=worker(opts, [theirs] * 4, fresh))
    # One loader holds the compiler and its plugins, so only work with the same plugins warms it.
    tools_of = lambda m: sorted({Path(v).name for k, v in m if k in ("plugin", "child-plugin")})
    print("plugins:", [tools_of(g) for g in groups], "and KotlinConf's:", [tools_of(m) for m in ours], flush=True)
    training = [with_tools(m, g, {"compiler", "plugin", "child-plugin"}) for g in groups for m in ours]
    for name, opts in settings.items():
        try:
            say(what="Kotlin trained on kotlinconf", setting=name, rounds=worker(opts, [training] * 8 + [theirs] * 1, fresh))
        except SystemExit as e:
            say(what="Kotlin trained on kotlinconf", setting=name, text=str(e))


def beside(m, compiler):
    """All plugins beside the compiler, so that every module uses one and the same compiler, whatever its plugins are."""
    return [["compiler", v] for k, v in compiler if k == "compiler"] + [["child-plugin" if k == "plugin" else k, v] for k, v in m if k != "compiler"]


def classes(messages):
    return sha256(repr([sorted((str(f.relative_to(value(m, "out"))), sha256(f.read_bytes()).hexdigest()) for f in Path(value(m, "out")).rglob("*") if f.is_file()) for m in messages]).encode()).hexdigest()[:16]


def kotlin2():
    """HomeSafe's Kotlin chain with one compiler, cold and warm from KotlinConf only."""
    capture_homesafe()
    args, theirs = biggest(HS, "debug")
    _, ours = biggest(RACE, "debug")
    fresh = lambda m: wipe(m, "out", "ic", "names")
    c2 = [a for a in args if a != "-XX:TieredStopAtLevel=1"]
    at = c2.index("-cp")
    c1, c2 = args, [*c2[:at], "-XX:FreqInlineSize=40", *c2[at:]]
    one = [beside(m, theirs[0]) for m in theirs]
    training = [beside(m, theirs[0]) for m in ours]
    plans = [("today", c1, [theirs]), ("C2, cold", c2, [theirs]), ("one compiler, C1, cold", c1, [one]), ("one compiler, C2, cold", c2, [one]),
             ("one compiler, C2, after 10 x kotlinconf", c2, [training] * 10 + [one] * 3), ("one compiler, C1, after 5 x kotlinconf", c1, [training] * 5 + [one] * 2),
             ("one compiler, C2, after 25 x kotlinconf", c2, [training] * 25 + [one]), ("today", c1, [theirs])]
    for name, opts, rounds in plans:
        try:
            say(what="Kotlin", setting=name, rounds=worker(opts, rounds, fresh), outputs=classes(theirs))
        except SystemExit as e:
            say(what="Kotlin", setting=name, text=str(e))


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

def tools(root=RACE):
    """Tandoor's Java part as a jar, with the class that runs a request, and R8's jars."""
    args, m = shrink(root=root)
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


# ---- the worker with D8 and R8 as one program

NATIVE = ("Worker", "Kotlin", "Calls24", "Names", "Javac", "BundleSign", "Tools", "ClassFiles", "Transform", "Dex", "D8Tool", "R8Tool", "Shrink")
STEPS = ("shrink", "dex", "dex-merge", "global-synthetics")


def lanes(command, messages, width, cwd=RACE):
    """All requests, `width` at a time, as the engine sends them. Gives back seconds of the whole process and processor time."""
    log = open(WORK / "lanes.log", "w+b")
    start = time.monotonic()
    p = subprocess.Popen(list(map(str, command)), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, cwd=cwd)
    watch, waiting, open_ = Watch(p.pid), list(enumerate(messages)), 0
    while waiting or open_:
        while waiting and open_ < width:
            i, m = waiting.pop(0)
            p.stdin.write(("".join(f"{k}\t{v}\n" for k, v in [["id", str(i)], *(x for x in m if x[0] != "id")]) + "\n").encode())
            p.stdin.flush()
            open_ += 1
        answer = []
        while (line := p.stdout.readline().decode()) not in ("\n", ""):
            answer.append(line)
        if "ok\ttrue\n" not in answer:
            log.seek(0)
            print("a step failed", "" if HS.exists() else ("".join(answer)[-2500:] + log.read()[-2500:].decode(errors="replace")), flush=True)
            p.kill()
            return dict(failed=True)
        ANSWERS.append("".join(answer))
        open_ -= 1
    took = time.monotonic() - start
    cpu = watch.sums()
    watch.go = False
    p.stdin.close()
    _, _, usage = os.wait4(p.pid, 0)
    return dict(seconds=round(took, 2), cpu=cpu, rss_mib=usage.ru_maxrss // 1024)


ANSWERS = []


def difference(a, b):
    """How two files differ, in numbers only."""
    x, y = a.read_bytes(), b.read_bytes()
    if a.name == "r8.json":
        def leaves(v, at=""):
            if isinstance(v, (dict, list)):
                return {k: w for n, x in (v.items() if isinstance(v, dict) else enumerate(v)) for k, w in leaves(x, f"{at}.{n}").items()}
            return {at: v if isinstance(v, (int, float, bool, type(None))) else "text of %d" % len(v)}
        l, r = (json.loads(z) for z in (x, y))
        ll, rr = leaves(l), leaves(r)
        return dict(equal=l == r, keys_moved=list(ll) != list(rr) and ll.keys() == rr.keys(), leaves=[len(ll), len(rr)], changed=[[k, ll.get(k), rr.get(k)] for k in sorted(ll.keys() | rr.keys()) if ll.get(k) != rr.get(k)][:20])
    if x[:2] == b"PK":
        from zipfile import ZipFile
        l, r = ({i.filename: i for i in ZipFile(f).infolist()} for f in (a, b))
        both = l.keys() & r.keys()
        return dict(entries=[len(l), len(r), len(both)], order=list(l) == list(r), content=sum(l[n].CRC != r[n].CRC for n in both), kinds=Counter(Path(n).suffix for n in both if l[n].CRC != r[n].CRC).most_common(5),
                    packed_only=sum(l[n].CRC == r[n].CRC and l[n].compress_size != r[n].compress_size for n in both), sizes=[len(x), len(y)])
    if x[:4] == b"dex\n":
        import struct
        names = ("strings", "types", "protos", "fields", "methods", "classes", "data")
        return dict(sizes=[len(x), len(y)], header={n: [struct.unpack_from("<I", z, 56 + 8 * i)[0] for z in (x, y)] for i, n in enumerate(names)}, bytes=sum(i != j for i, j in zip(x, y)))
    l, r = x.split(b"\n"), y.split(b"\n")
    only = Counter(l) - Counter(r), Counter(r) - Counter(l)
    return dict(lines=[len(l), len(r)], only=[sum(o.values()) for o in only], moved=Counter(l) == Counter(r))


def diff():
    """Which outputs of R8 the program makes differently for HomeSafe, and whether the newer JDK in it is the reason. Names of R8's own files and numbers only."""
    capture_homesafe()
    program = IMAGES / "trained"
    program.chmod(0o755)
    args, theirs = shrink(root=HS)
    jars, _ = [v for k, v in shrink()[1] if k == "d8"], None
    m = with_tools(theirs, shrink()[1], {"d8"})
    oracle = download("https://download.oracle.com/graalvm/25/archive/graalvm-jdk-25.0.4_linux-x64_bin.tar.gz", "oracle")
    source, classes = HERE.parents[1] / "worker", WORK / "native-classes"
    api = args[args.index("-cp") + 1].split(":")[1:]
    subprocess.run([JAVA21 / "bin/javac", "--release", "17", "-nowarn", "-d", classes, "-cp", ":".join([*jars, *api]), source / "native/tandoor/Native.java", *(source / f"src/tandoor/{n}.java" for n in NATIVE)], check=True)
    cp, sizes, config = ":".join([str(classes), *jars]), ["-Xmx6g", "-Xss8m"], WORK / "config"
    settings = {"JVM today": [JAVA21 / "bin/java", *args], "program": [program, *sizes], "its classes on JDK 21": [JAVA21 / "bin/java", *sizes, "-cp", cp, "tandoor.Native"],
                "its classes on JDK 25, traced": [oracle / "bin/java", f"-agentlib:native-image-agent=config-output-dir={config}", *sizes, "-cp", cp, "tandoor.Native"]}
    if os.environ.get("QUICK"):
        settings = {n: settings[n] for n in ("JVM today", "program")}
    kept = {}
    for name, command in settings.items():
        clean_outputs([m])
        ANSWERS.clear()
        row = lanes(command, [m], 1)
        text = "".join(ANSWERS)
        folder = kept[name] = WORK / f"kept-{len(kept)}"
        folder.mkdir()
        for k in ("out", "reports", "profileOut", "resOut", "javaOut"):
            v = value(m, k)
            if v and Path(v).exists():
                (shutil.copytree if Path(v).is_dir() else shutil.copyfile)(v, folder / k)
        say(what="R8 for the comparison", setting=name, **row, log=len(text), warnings=text.count("w: "), thrown=Counter(re.findall(r"\b(?:java|kotlin|com\.android\.tools)[\w.$]*(?:Exception|Error)\b", text)).most_common(9))
        for f in sorted(kept["JVM today"].rglob("*")):
            g = folder / f.relative_to(kept["JVM today"])
            if f.is_file() and f.name != "resources.txt" and (not g.is_file() or f.read_bytes() != g.read_bytes()):
                say(what="differs", setting=name, file=str(f.relative_to(kept["JVM today"])), **(difference(f, g) if g.is_file() else {"missing": True}))
    if os.environ.get("QUICK"):
        return
    time.sleep(5)
    found = json.loads(next(config.glob("reachability-metadata.json")).read_text())
    ours = lambda n: bool(re.match(r"(\[?L?)?(java|javax|jdk|sun|kotlin|kotlinx|com\.android\.tools|tandoor)\b", str(n)))
    print("reflection:", [e.get("type") for e in found.get("reflection", []) if ours(e.get("type"))], flush=True)
    print("resources:", [e.get("glob") for e in found.get("resources", [])], flush=True)


def written(messages):
    return sha256(repr([outputs(m) for m in messages if value(m, "step") == "shrink"] + [sorted((str(f.relative_to(value(m, "out"))), sha256(f.read_bytes()).hexdigest()) for f in Path(value(m, "out")).rglob("*") if f.is_file())
                        for m in messages if value(m, "step") != "shrink"]).encode()).hexdigest()[:16]


def clean_outputs(messages):
    for m in messages:
        wipe(m, "out")


def d8_steps(root):
    file = max((root / "recorded" / "debug").glob("*.requests"), key=lambda f: f.stat().st_size)
    return file.with_suffix(".args").read_bytes().decode().split("\0")[:-1], [m for m in requests(file) if value(m, "step") == "dex"]


def race_programs(root, app, programs, change=lambda m: m):
    """R8 and D8 of one app: Tandoor's JVM as it is today against each program."""
    r8_args, shrinks = shrink(root=root)
    d8_args, dexes = d8_steps(root)
    shrinks, dexes = change(shrinks), [change(m) for m in dexes]
    r8 = {"JVM today": [JAVA21 / "bin/java", *r8_args], **programs}
    d8 = {"JVM today": [JAVA21 / "bin/java", *d8_args], **programs}
    for order in (1, -1):
        for what, commands, work, width in (("R8", r8, [shrinks], 1), ("D8, 4 at a time", d8, dexes, 4)):
            for name in list(commands)[::order]:
                clean_outputs(work)
                FIRST.clear()
                row = lanes(commands[name], work, width)
                say(what=what, app=app, setting=name, **row, outputs=written(work))


def image():
    args, m = shrink()
    dexes = d8_steps(RACE)[1]
    jars, api = [v for k, v in m if k == "d8"], args[args.index("-cp") + 1].split(":")[1:]
    source, classes = HERE.parents[1] / "worker", WORK / "native-classes"
    subprocess.run([JAVA21 / "bin/javac", "--release", "17", "-nowarn", "-d", classes, "-cp", ":".join([*jars, *api]), source / "native/tandoor/Native.java", *(source / f"src/tandoor/{n}.java" for n in NATIVE)], check=True)
    cp = ":".join([str(classes), *jars])
    oracle = download("https://download.oracle.com/graalvm/25/latest/graalvm-jdk-25_linux-x64_bin.tar.gz", "oracle")
    config, sizes = WORK / "config", ["-Xmx6g", "-Xss8m"]
    IMAGES.mkdir(exist_ok=True)
    say(what="tracing", **lanes([oracle / "bin/java", f"-agentlib:native-image-agent=config-output-dir={config}", *sizes, "-cp", cp, "tandoor.Native"], [m, *dexes[:40]], 1))
    time.sleep(3)

    def build(name, *flags):
        start, exe = time.monotonic(), IMAGES / name
        r = subprocess.run(list(map(str, [oracle / "bin/native-image", "-cp", cp, "--no-fallback", "-H:+UnlockExperimentalVMOptions", f"-H:ConfigurationFileDirectories={config}", "-H:IncludeResources=.*",
                           "-march=x86-64-v3", "--gc=G1", *flags, "-o", exe, "tandoor.Native"])), capture_output=True, text=True, cwd=WORK)
        say(what="image", setting=name, seconds=round(time.monotonic() - start, 1), code=r.returncode, mb=round(exe.stat().st_size / 1e6, 1) if exe.exists() else None, text=(r.stdout + r.stderr)[-1500:] if r.returncode else "")
        if r.returncode:
            raise SystemExit("no image")
        return exe
    train, profile = build("train", "--pgo-instrument"), WORK / "r8.iprof"
    say(what="instrumented", **lanes([train, *sizes, f"-XX:ProfilesDumpFile={profile}"], [m, *dexes], 1))
    for _ in range(60):
        if profile.exists():
            break
        time.sleep(1)
    train.unlink()
    trained = build("trained", "-O3", f"--pgo={profile}")
    for f in IMAGES.iterdir():
        if f.name != "trained":
            print("also made", f.name, f.stat().st_size, flush=True)
    subprocess.run(["zstd", "-q", "-19", "-T0", trained, "-o", IMAGES / "trained.zst"], check=True)
    say(what="packed", mb=round((IMAGES / "trained.zst").stat().st_size / 1e6, 1))
    race_programs(RACE, "kotlinconf", {"program": [trained, *sizes]})


def community():
    """The free edition: no G1, no profile. Its serial collector copies less often with a larger young generation."""
    args, m = shrink()
    dexes = d8_steps(RACE)[1]
    jars, api = [v for k, v in m if k == "d8"], args[args.index("-cp") + 1].split(":")[1:]
    source, classes, config = HERE.parents[1] / "worker", WORK / "native-classes", WORK / "config"
    subprocess.run([JAVA21 / "bin/javac", "--release", "17", "-nowarn", "-d", classes, "-cp", ":".join([*jars, *api]), source / "native/tandoor/Native.java", *(source / f"src/tandoor/{n}.java" for n in NATIVE)], check=True)
    cp = ":".join([str(classes), *jars])
    ce = download("https://github.com/graalvm/graalvm-ce-builds/releases/download/graal-25.6.5.1/graalvm-community-jdk-25i6-25.0.5.1_linux-x64_bin.tar.gz", "ce")
    lanes([ce / "bin/java", f"-agentlib:native-image-agent=config-output-dir={config}", "-Xmx6g", "-Xss8m", "-cp", cp, "tandoor.Native"], [m, *dexes[:40]], 1)
    time.sleep(3)
    start, exe = time.monotonic(), WORK / "community"
    r = subprocess.run(list(map(str, [ce / "bin/native-image", "-cp", cp, "--no-fallback", "-H:+UnlockExperimentalVMOptions", f"-H:ConfigurationFileDirectories={config}", r"-H:IncludeResources=(?!.*\.class$).*",
                       "-march=x86-64-v3", "-O3", "-o", exe, "tandoor.Native"])), capture_output=True, text=True, cwd=WORK)
    say(what="image", setting="community", seconds=round(time.monotonic() - start, 1), code=r.returncode, mb=round(exe.stat().st_size / 1e6, 1) if exe.exists() else None, text=(r.stdout + r.stderr)[-1500:] if r.returncode else "")
    programs = {name: [exe, "-Xmx6g", "-Xss8m", *more] for name, more in (("community", []), ("community, 2g young", ["-Xmn2g"]), ("community, 3g young", ["-Xmn3g"]))}
    race_programs(RACE, "kotlinconf", programs)
    capture_homesafe()
    _, ours = shrink()
    race_programs(HS, "homesafe", programs, lambda x: with_tools(x, ours, {"d8"}))


def homesafe():
    """The program that only KotlinConf trained, on HomeSafe. Its R8 is KotlinConf's version, so Java gets the same jars."""
    capture_homesafe()
    program = IMAGES / "trained"
    program.chmod(0o755)
    _, ours = shrink()
    _, theirs = shrink(root=HS)
    jars = lambda m: [v.rsplit("/", 2)[-2:] for k, v in m if k == "d8"]
    print("R8:", jars(ours), jars(theirs), flush=True)
    swap = lambda m: with_tools(m, ours, {"d8"})
    race_programs(HS, "homesafe", {"program": [program, "-Xmx6g", "-Xss8m"]}, swap)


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
