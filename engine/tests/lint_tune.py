"""Where a clean lint run spends its time, and which settings of its Java process shorten it.

    python3 -Bu tests/lint_tune.py TANDOOR PROJECT PLAN [ARGUMENT OF tandoor lint…]

Lets Tandoor lint PROJECT once from nothing. Then it starts lint's Java process again and again with the command lines that
Tandoor wrote, once for each setting of the plan and in both directions, and requires the same bytes in every report.
Prints times and names of lint's own classes, nothing of the project. Linux only.
"""
from collections import Counter, defaultdict
from difflib import unified_diff
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
from time import monotonic, sleep, time
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
SOURCE = HERE.parent / "crates/tandoor/src/LintJobs.java"
TIER4 = ["-XX:Tier4InvocationThreshold=20000", "-XX:Tier4MinInvocationThreshold=2400",
         "-XX:Tier4CompileThreshold=60000", "-XX:Tier4BackEdgeThreshold=160000"]
PARALLEL = ["-XX:+UseParallelGC"]
SWEEP = ["-XX:SweeperThreshold=100"]
TODAY = dict(at_once=3, heap=4096, options=[*TIER4, *PARALLEL], extra=SWEEP, memo=True)


def variant(**change):
    return {**TODAY, **change}


PLANS = {
    "inline": {"today": TODAY, "JVM default": variant(inline=None), "hot 40": variant(inline=40), "hot 100": variant(inline=100)},
    "profile": {"today": TODAY, "profiled": variant(profile=True)},
    "at-once": {"today": TODAY, "one": variant(at_once=1, heap=2048), "two": variant(at_once=2, heap=3072), "four": variant(at_once=4, heap=5120)},
    "compiler": {"today": TODAY, "java's own thresholds": variant(options=PARALLEL), "C1 only": variant(options=[*PARALLEL, "-XX:TieredStopAtLevel=1"]),
                 "one compiler thread less": variant(extra=[*SWEEP, "-XX:CICompilerCount=2"])},
    "memory": {"today": TODAY, "6 GiB": variant(heap=6144), "two GC threads": variant(extra=[*SWEEP, "-XX:ParallelGCThreads=2"]),
               "large young": variant(heap=6144, extra=[*SWEEP, "-Xmn3g"]), "serial": variant(options=[*TIER4, "-XX:+UseSerialGC"])},
    "memo": {"today": TODAY, "no memo": variant(memo=False)},
    "gc": {"today": TODAY, "metaspace": variant(extra=[*SWEEP, "-XX:MetaspaceSize=512m"]), "metaspace, 5 GiB": variant(heap=5120, extra=[*SWEEP, "-XX:MetaspaceSize=512m"])},
    "code": {"today": TODAY, "java's own threshold": variant(extra=[])},
    # What would be gained at most if reports were made while modules still compile.
    "overlap": {"one after the other": variant(compile="before"), "overlapping": variant(compile="meanwhile")},
    "four": {"today": TODAY, "four": variant(at_once=4, heap=5120)},
    "classes": {"today": TODAY, "archive": variant(archive=True), "unverified": variant(extra=[*SWEEP, "-XX:+UnlockDiagnosticVMOptions", "-XX:-BytecodeVerificationRemote"])},
}


def instrumented(memo):
    """LintJobs that also says when each command line ran and which threads used the processor."""
    text = SOURCE.read_text() + (SOURCE.with_name("LintMemo.java").read_text() if memo else "")

    def put(old, new):
        nonlocal text
        assert text.count(old) == 1, old
        text = text.replace(old, new)
    put("public final class LintJobs {", """public final class LintJobs {
    private static final PrintStream LOG = System.err;
    private static void threads() throws IOException {
        if (!Files.isDirectory(Path.of("/proc/self/task"))) return;
        try (var tasks = Files.list(Path.of("/proc/self/task"))) {
            for (Path t : (Iterable<Path>) tasks::iterator) {
                String s = Files.readString(t.resolve("stat"));
                String[] f = s.substring(s.lastIndexOf(')') + 2).split(" ");
                LOG.println("THREAD " + (Long.parseLong(f[11]) + Long.parseLong(f[12])) + " " + s.substring(s.indexOf('(') + 1, s.lastIndexOf(')')));
            }
        }
    }""")
    put("run(Path.of(job));", """{
                    long a = System.currentTimeMillis();
                    run(Path.of(job));
                    LOG.println("JOB " + a + " " + System.currentTimeMillis() + " " + job);
                }""")
    put("        System.setOut(divided", '        LOG.println("MAIN " + System.currentTimeMillis());\n        System.setOut(divided')
    if memo:
        put("        // Not inside of the map", "        ASKED.incrementAndGet(); if (answer != null) KNOWN.incrementAndGet();\n        long since = System.nanoTime();\n        // Not inside of the map")
        put("        return answer.orElse(null);", "        SPENT.addAndGet(System.nanoTime() - since);\n        return answer.orElse(null);")
        put("    private LintMemo(", "    static final java.util.concurrent.atomic.AtomicLong ASKED = new java.util.concurrent.atomic.AtomicLong(), KNOWN = new java.util.concurrent.atomic.AtomicLong(), SPENT = new java.util.concurrent.atomic.AtomicLong();\n    private LintMemo(")
        put("        System.exit(0);", '        LOG.println("ASKED " + LintMemo.ASKED + " " + LintMemo.KNOWN + " " + LintMemo.SPENT.get() / 1000000);\n        System.exit(0);')
    put("        System.exit(0);", "        threads();\n        System.exit(0);")
    return text


class Busy(Thread):
    """How many processors the whole machine used, second by second."""
    def __init__(self):
        super().__init__(daemon=True)
        self.seen, self.done = [], Event()

    def run(self):
        while Path("/proc/stat").exists():
            v = list(map(int, Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]))
            self.seen.append((time(), sum(v) - v[3] - v[4]))
            if self.done.wait(1):
                break

    def between(self, a, b):
        s = [x for x in self.seen if a <= x[0] <= b]
        return round((s[-1][1] - s[0][1]) / os.sysconf("SC_CLK_TCK") / (s[-1][0] - s[0][0]), 2) if len(s) > 1 else None


def size(job):
    total = 0
    for n in ET.parse(job.with_name("project.xml")).getroot().iter():
        if n.tag in ("src", "resource"):
            p = Path(n.get("file") or n.get("dir"))
            total += sum(f.stat().st_size for f in p.rglob("*") if f.is_file()) if p.is_dir() else p.stat().st_size if p.is_file() else 0
    return total


def reports(jobs):
    found = {}
    for job in jobs:
        for f in (*job.parent.glob("results.*"), job.with_suffix(".text"), job.with_suffix(".code")):
            if f.exists():
                found[str(f)] = sha256(f.read_bytes()).hexdigest()
    return found


def replay(root, home, jobs, setting, folder, log):
    java = Path(os.environ["JAVA_HOME"]) / "bin/java"
    launcher = folder / "LintJobs.java"
    source = instrumented(setting["memo"])
    if setting.get("compile") == "meanwhile":
        assert source.count("jobs.poll()") == 1
        source = source.replace("jobs.poll()", "take(jobs)").replace("public final class LintJobs {", """public final class LintJobs {
    private static String take(ConcurrentLinkedQueue<String> jobs) {
        Path copy = Path.of("../copy/.tandoor/debug");
        long deadline = System.nanoTime() + 600_000_000_000L;
        while (!jobs.isEmpty()) {
            if (System.nanoTime() > deadline) Runtime.getRuntime().halt(1);
            if (Files.exists(copy.resolve("manifest-ready"))) {
                for (String name : jobs) {
                    var module = Path.of(name).getParent().getParent().getFileName();
                    if (Files.exists(copy.resolve(module).resolve("ready")) && jobs.remove(name)) return name;
                }
            }
            java.util.concurrent.locks.LockSupport.parkNanos(10000000L);
        }
        return null;
    }""")
    launcher.write_text(source)
    archive, options = folder / "lint.jsa", []
    main = ["-cp", str(home / "lib/lint-classpath.jar"), str(launcher)]
    if setting.get("archive"):
        # The JVM checks that the class path is still the one of the archive, by the time of each jar.
        jar = folder / "jobs.jar"
        if not jar.exists():
            subprocess.run([java.with_name("javac"), "-cp", home / "lib/lint-classpath.jar", "-d", folder / "classes", launcher], check=True)
            subprocess.run([java.with_name("jar"), "cf", jar, "-C", folder / "classes", "."], check=True)
        main = ["-cp", f"{jar}{os.pathsep}{home / 'lib/lint-classpath.jar'}", "LintJobs"]
        options = [f"-XX:SharedArchiveFile={archive}"] if archive.exists() else [f"-XX:ArchiveClassesAtExit={archive}"]
    if setting["at_once"] >= 3 and (limit := setting.get("inline", 70)) is not None:
        options.append(f"-XX:FreqInlineSize={limit}")
    if setting.get("profile"):
        options += [f"-XX:StartFlightRecording=filename={folder / 'lint.jfr'},settings={HERE / 'lint_profile.jfc'},dumponexit=true", "-XX:FlightRecorderOptions=stackdepth=512",
                    f"-Xlog:exceptions=info:file={folder / 'thrown.log'}::filesize=0"]
    for job in jobs:
        for f in (*job.parent.glob("results.*"), job.with_suffix(".text"), job.with_suffix(".code")):
            f.unlink(missing_ok=True)
    gc = folder / "gc.log"
    gc.unlink(missing_ok=True)
    command = [java, f"-Xmx{setting['heap']}m", "-XX:+ExitOnOutOfMemoryError", "-XX:ReservedCodeCacheSize=512m", *setting["options"], *setting["extra"], *options,
               f"-Xlog:gc:file={gc}", f"-Dcom.android.tools.lint.bindir={home}", *main, str(setting["at_once"]), *map(str, jobs)]
    start = monotonic()
    with open(log, "wb") as out:
        p = subprocess.Popen(list(map(str, command)), cwd=root, stdin=subprocess.PIPE, stdout=out, stderr=out)
        _, status, usage = os.wait4(p.pid, 0)
        p.returncode = os.waitstatus_to_exitcode(status)
    seconds = monotonic() - start
    p.stdin.close()
    if p.returncode:
        sys.exit(f"lint ended with {p.returncode}")
    text = log.read_text(errors="replace")
    ran = [(int(a), int(b), Path(j).parts[-3]) for a, b, j in re.findall(r"^JOB (\d+) (\d+) (.*)$", text, re.M)]
    began = int(re.search(r"^MAIN (\d+)$", text, re.M)[1])
    threads = Counter()
    for ticks, name in re.findall(r"^THREAD (\d+) (.*)$", text, re.M):
        kind = next((k for k in ("lint-", "C1", "C2", "GC", "G1", "VM ", "Kotlin", "ForkJoin", "DefaultDispatch") if name.startswith(k)), "other")
        threads[kind.strip(" -")] += int(ticks) / os.sysconf("SC_CLK_TCK")
    pauses = Counter()
    for why, ms in re.findall(r"(Pause .*?\)) .*?([\d.]+)ms$", gc.read_text(), re.M):
        pauses[why] += float(ms) / 1000
    first, last = min(a for a, _, _ in ran), max(b for _, b, _ in ran)
    lanes = sum(b - a for a, b, _ in ran) / 1000
    asked = re.search(r"^ASKED (\d+) (\d+) (\d+)$", text, re.M)
    memo = dict(zip(("asked", "known", "ms"), map(int, asked.groups()))) if asked else None
    return dict(memo=memo, seconds=round(seconds, 2), cpu=round(usage.ru_utime + usage.ru_stime, 1), peak_mib=usage.ru_maxrss // 1024,
                before=round(seconds - (last - began) / 1000, 2), idle=round(setting["at_once"] * (last - first) / 1000 - lanes, 1),
                gc={k: round(v, 1) for k, v in pauses.items()}, threads={k: round(v, 1) for k, v in threads.most_common()},
                jobs=[(j, round((a - began) / 1000, 1), round((b - a) / 1000, 1)) for a, b, j in sorted(ran)])


class Compile:
    """What `tandoor lint` does before it starts lint, in a copy of the project. The lint it finds there says nothing."""
    def __init__(self, command, root, env):
        self.copy = root.with_name("copy")
        shutil.copytree(root, self.copy, symlinks=True, ignore=shutil.ignore_patterns(".tandoor"))
        script = Path(os.environ["ANDROID_HOME"]) / "cmdline-tools/0.1/bin/lint"
        script.parent.mkdir(parents=True, exist_ok=True)
        script.write_text("#!/bin/sh\n")
        script.chmod(0o755)
        self.command, self.env = [*command, "--offline"], {**env, "TANDOOR_CMDLINE_TOOLS": "0.1"}

    def start(self):
        shutil.rmtree(self.copy / ".tandoor", ignore_errors=True)
        return subprocess.Popen(self.command, cwd=self.copy, env=self.env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)

    def end(self, process):
        assert b"lint did not write its report" in process.communicate()[0], "the modules did not compile"


def main():
    tandoor, root, plan, *arguments = sys.argv[1:]
    root, settings = Path(root).resolve(), PLANS[plan]
    home = Path(os.environ["ANDROID_HOME"]) / "cmdline-tools" / os.environ["TANDOOR_CMDLINE_TOOLS"]
    command = [Path(tandoor).resolve(), "lint", *arguments, "--once", "--json"]
    env = {**os.environ, "TANDOOR_CACHE": "off"}
    rows = []
    with TemporaryDirectory() as temp:
        temp = Path(temp)

        def lint(*more):
            r = subprocess.run([*command, *more], cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            report = json.loads(r.stdout)
            assert report.get("ok") is True, "lint failed"
            return report
        lint()
        shutil.rmtree(root / ".tandoor")
        busy = Busy()
        busy.start()
        start = time()
        lint("--offline")
        end = time()
        busy.done.set()
        launched = next(iter(root.glob(".tandoor/*/LintJobs.java"))).stat().st_mtime
        print(f"clean run: {end - start:.1f} s, {launched - start:.1f} s before lint's process,",
              f"with {busy.between(start, launched)} and then {busy.between(launched, end)} processors at work", flush=True)
        print("busy, every 10 s:", [busy.between(start + a, start + a + 10) for a in range(0, int(end - start), 10)])
        jobs = sorted(root.glob(".tandoor/*/*/lint/arguments"), key=size, reverse=True)
        print(len(jobs), "reports")
        expected = reports(jobs)
        names = list(settings)
        compile = Compile(command, root, env) if plan == "overlap" else None
        if plan == "classes":
            replay(root, home, jobs, settings["archive"], temp, temp / "log")
        said = {j: j.with_suffix(".text").read_text(errors="replace").splitlines() for j in jobs}
        for pair, turn in enumerate((names, names[::-1]), 1):
            for name in turn:
                if pair == 2 and settings[name].get("profile"):
                    continue
                from clean_race import available, cpu
                memory, used = available(), cpu()
                low, done = [memory], Event()
                def sample():
                    while not done.wait(0.25):
                        low[0] = min(low[0], available())
                Thread(target=sample, daemon=True).start()
                start = monotonic()
                process = compile.start() if compile else None
                if settings[name].get("compile") == "before":
                    compile.end(process)
                elif process:
                    # Until then only the modules compile that all others need.
                    sleep(15)
                r = replay(root, home, jobs, settings[name], temp, temp / "log")
                if process:
                    if settings[name]["compile"] == "meanwhile":
                        compile.end(process)
                    r = dict(r, lint=r["seconds"], seconds=round(monotonic() - start, 2))
                done.set()
                r.update(used_mib=memory-low[0], total_cpu=round(cpu()-used,1))
                same = reports(jobs) == expected
                print(json.dumps(dict(setting=name, pair=pair, same=same, **r)), flush=True)
                rows.append(dict(setting=name, pair=pair, same=same, **r))
                if not same:
                    now = reports(jobs)
                    kinds = Counter(("missing " if k not in now else "") + Path(k).name for k, v in expected.items() if now.get(k) != v)
                    print("DIFFERENT", dict(kinds), flush=True)
                    sys.exit("different reports")
                if settings[name].get("profile"):
                    subprocess.run([Path(os.environ["JAVA_HOME"]) / "bin/java", "-Xmx3g", HERE / "LintProfile.java", temp / "lint.jfr"], check=True)
                    thrown = Counter()
                    with open(temp / "thrown.log", errors="replace") as lines:
                        for line in lines:
                            if m := re.search(r"Exception <a '([\w/$]+)'(?:.*(non-null is null: method (?:org\.jetbrains|com\.(?:android|intellij))[\w.$]+))?", line):
                                thrown[" ".join(filter(None, m.groups()))] += 1
                    print("THROWN", sum(thrown.values()), thrown.most_common(12), flush=True)
    if len(rows) < 2:
        return
    by = defaultdict(list)
    for r in rows:
        by[r["setting"]].append(r["seconds"])
    base = by.get("today") or by[names[0]]
    for name, s in by.items():
        print(f"{name}: {s} s, {100 * (sum(s) / len(s) / (sum(base) / len(base)) - 1):+.1f}%")
    Path("metrics.json").write_text(json.dumps(dict(plan=plan, cpu_count=os.cpu_count(), rows=rows), indent=1) + "\n")


if __name__ == "__main__":
    main()
