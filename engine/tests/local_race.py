"""Compare warm Gradle and two Tandoor revisions. Run via engine-local-race.yml."""
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stdout
import json
import os
from pathlib import Path
import re
import shutil
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event
import time
from xml.etree import ElementTree
from zipfile import ZipFile

from duckduckgo_profile import prepare, sha256
from kotlinconf_migrate import migrate
from local_edits import CASES, Edits, PROJECTS

TOOLS = ("gradle", "main", "candidate")
# Compare the project's normal Kotlin daemon with the clean race's larger
# single heap. Keep tiered compilation enabled for long-lived daemons.
SETTINGS = {
    "project": [],
    "6g": ["-Dorg.gradle.jvmargs=-Xmx6g -XX:+UseParallelGC -XX:ReservedCodeCacheSize=512m -Dfile.encoding=UTF-8",
           "-Pkotlin.compiler.execution.strategy=in-process"],
}


def order(index, runner):
    return TOOLS[::1 if (index + runner) % 2 == 0 else -1]


def command(p, tool, setting, test, offline):
    if tool == "gradle":
        target = [p.test_module + ":" + p.test_task, "--tests", "localrace.MessageTest"] if test else [
            p.module + ":assemble" + p.variant[0].upper() + p.variant[1:]]
        return ["./gradlew", "--daemon", "--parallel", "--configuration-cache", "--build-cache", "--no-scan",
                "--console=plain", "--max-workers=4", "-Pkotlin.incremental=true", "-Dpts.enabled=false",
                *SETTINGS[setting], *(["--offline"] if offline else []), *target]
    target = ["test", p.test_module, "--only", "localrace.MessageTest"] if test else ["build", p.module]
    return ["tandoor", *target, "--variant", p.variant, "--locked", "--json", *(["--offline"] if offline else [])]


def sample(done):
    # Only one build system runs at a time. Include resident workers and daemons,
    # and count the runner's free memory independently of process ownership.
    peak, free = 0, float("inf")
    while True:
        rows = subprocess.check_output(["ps", "-eo", "comm=,rss="], text=True, timeout=10)
        rss = sum(int(size) for name, size in (line.rsplit(None, 1) for line in rows.splitlines())
                  if name.strip() in {"java", "tandoor", "aapt2", "kotlinc"})
        available = int(re.search(r"MemAvailable:\s+(\d+)", Path("/proc/meminfo").read_text())[1])
        peak, free = max(peak, rss), min(free, available)
        if done.wait(0.25):
            return dict(peak_mib=round(peak / 1024), available_mib=round(free / 1024))


def run(root, env, args):
    done = Event()
    with ThreadPoolExecutor(max_workers=1) as pool:
        memory = pool.submit(sample, done)
        start = time.monotonic()
        try:
            proc = subprocess.run(args, cwd=root, env=env, capture_output=True, timeout=2700)
        finally:
            seconds = time.monotonic() - start
            done.set()
    if proc.returncode:
        if os.environ["APP"] != "homesafe":
            print(proc.stdout[-2400:].decode(errors="replace"), proc.stderr[-2400:].decode(errors="replace"))
        raise RuntimeError("build command failed")
    return proc.stdout, dict(seconds=round(seconds, 4), **memory.result())


def check_test(xml, revision):
    tests = list(ElementTree.parse(xml).iter("testcase"))
    if len(tests) != 1 or tests[0].get("classname") != "localrace.MessageTest" or tests[0].get("name") != f"revision{revision}":
        raise ValueError("wrong test selection or stale result")
    if any(tests[0].find(tag) is not None for tag in ("skipped", "failure", "error")):
        raise ValueError("test did not pass")


def check_marker(apk, marker, entry):
    with ZipFile(apk) as z:
        for name in z.namelist():
            if re.fullmatch(entry, name):
                data = z.read(name)
                if marker.encode() in data or marker.encode("utf-16le") in data:
                    return
    raise ValueError("stale APK payload")


def dex_digest(apk):
    # ZIP CRCs are sufficient to reject a no-op. The clean check uses the
    # signed APK's SHA-256, including packing, alignment and all other entries.
    with ZipFile(apk) as z:
        return sorted((f.filename, f.CRC, f.file_size) for f in z.infolist() if re.fullmatch(r"classes\d*\.dex", f.filename))


def profile(steps):
    # No project-supplied strings in the report, including exception details.
    times = defaultdict(float)
    for step in steps:
        kind = step["step"].split()[-1]
        key = kind if kind in ("kotlin", "ksp", "dex", "apk", "link", "javac", "manifest", "resources") else "other"
        times[key] += step["seconds"]
    return {k: round(t, 4) for k, t in times.items()}


class Arm:
    def __init__(self, tool, edits, temp):
        self.tool, self.root, self.temp = tool, edits.root, temp
        self.edits = edits
        self.project = self.edits.project
        self.setting = "project"
        self.env = dict(os.environ, TANDOOR_CACHE="on", TANDOOR_STORE=str(temp / (tool + "-store")),
                        XDG_RUNTIME_DIR=str(temp / tool), TANDOOR_STRICT_IMPORT="1")
        self.env.pop("CI", None)
        if tool != "gradle":
            # A private runtime path makes it possible to verify continuity of
            # the server between requests, including the very short no-op.
            self.runtime = Path(self.env["XDG_RUNTIME_DIR"])
            self.runtime.mkdir(mode=0o700)
            self.socket = None
            self.env["PATH"] = str(temp / "bin" / tool) + os.pathsep + self.env["PATH"]
            self.env["TANDOOR_OUT"] = str(temp / (tool + "-out"))
        self.lock = None if tool == "gradle" else (self.root / "tandoor.lock").read_bytes()
        self.hashes = {}

    def stop(self):
        args = ["./gradlew", "--stop"] if self.tool == "gradle" else ["tandoor", "stop"]
        subprocess.run(args, cwd=self.root, env=self.env, capture_output=True, check=True, timeout=120)
        if self.tool != "gradle":
            self.socket = None

    def build(self, case, revision, *, offline=True, clean=False, marker=None, same=None):
        test = case == "test"
        p = self.project
        args = command(p, self.tool, self.setting, test, offline)
        env = self.env
        if clean:
            args.append("--once")
            env = dict(env, TANDOOR_CACHE="off", TANDOOR_OUT=str(self.temp / f"clean-{revision}"))
        print(self.tool, revision, case, flush=True)
        stdout, row = run(self.root, env, args)
        if self.tool == "gradle":
            if offline and revision and case != "prime" and b"Reusing configuration cache" not in stdout:
                raise ValueError("Gradle configuration was not reused")
            if revision and case not in ("prime", "restart") and b"Starting a Gradle Daemon" in stdout:
                raise ValueError("lost Gradle daemon")
            if test:
                folder = self.root / p.test_dir / "build/test-results" / p.test_task
                xml, = folder.glob("TEST-*.xml")
                check_test(xml, revision)
            else:
                folder = self.root / p.app / "build/outputs/apk"
                apk, = folder.rglob("*.apk")
        else:
            if not clean:
                socket, = (self.runtime / "tandoor").glob("*.sock")
                stat = socket.stat()
                identity = (stat.st_ino, stat.st_ctime_ns)
                if self.socket is not None and self.socket != identity:
                    raise ValueError("lost Tandoor server")
                self.socket = identity
            data = json.loads(stdout)
            if not data["ok"] or (self.root / "tandoor.lock").read_bytes() != self.lock:
                raise ValueError("unsuccessful build or lock changed")
            if test:
                if (data["passed"], data["failed"], data["skipped"]) != (1, 0, 0):
                    raise ValueError("wrong test result")
                check_test(self.root / data["modules"][0]["xml"], revision)
            else:
                apk = (self.root / data["apk"]).resolve(strict=True)
                if not data["signed"] or not apk.is_relative_to(Path(env["TANDOOR_OUT"])):
                    raise ValueError("unsigned or unexpected output")
                if case == "unchanged" and data["steps"]:
                    raise ValueError("unchanged build ran steps")
                row["steps"] = profile(data["steps"])
                digest = sha256(apk)
                if same and digest != self.hashes[same]:
                    raise ValueError("wrong restored or clean APK")
                self.hashes[case] = digest
        if case.endswith("-signature"):
            # A change in the boxed parameter type must change the packaged DEX.
            previous = self.previous_dex
            if dex_digest(apk) == previous:
                raise ValueError("signature edit left DEX unchanged")
        if case in ("low-body", "app-signature", "middle-signature"):
            self.previous_dex = dex_digest(apk)
        if marker:
            check_marker(apk, marker, r"classes\d*\.dex")
        if case in ("manifest", "clean"):
            check_marker(apk, f"rev_{revision}", "AndroidManifest.xml")
        if case in ("value", "new-resource", "branch"):
            key = f"local_new_{revision}" if case == "new-resource" else f"value_{revision + (100 if case == 'branch' else 0)}"
            check_marker(apk, key, "resources.arsc")
        print(row, flush=True)
        return row

    def warm(self):
        try:
            self.build("prime", 0, offline=False)
            self.build("test", 0, offline=False)
            # The online and offline invocations can have different configuration keys.
            self.build("prime", 0)
            self.build("test", 0)
        finally:
            self.stop()

    def session(self, revision):
        e = self.edits
        self.hashes.clear()
        rows = {}
        try:
            rows["restart"] = self.build("restart", revision)
            hot = 50 + revision
            e.change("app-body", hot)
            self.build("warm", revision, marker=f"local_app_{hot}_body")
            rows["unchanged"] = self.build("unchanged", revision, same="warm")
            e.change("app-body", revision)
            rows["app-body"] = self.build("app-body", revision, marker=f"local_app_{revision}_body")
            e.change("app-body", hot)
            rows["undo"] = self.build("undo", revision, same="warm", marker=f"local_app_{hot}_body")
            with TemporaryDirectory(dir=self.temp) as tmp:
                switch = e.branches(Path(tmp) / "branches", revision)
                self.build("seed-b", revision, marker=f"local_app_{revision}_body")
                switch("a")
                self.build("seed-a", revision, same="warm", marker=f"local_app_{hot}_body")
                switch("b")
                rows["branch"] = self.build("branch", revision, same="seed-b", marker=f"local_app_{revision}_body")
            for case in CASES[CASES.index("middle-body"):]:
                e.change(case, revision)
                marker = None
                if case.endswith("-body"):
                    marker = f"local_{case.split('-')[0]}_{revision}_body"
                elif case == "compose":
                    marker = f"local_title_{revision}"
                rows[case] = self.build(case, revision, marker=marker)
            return rows
        finally:
            self.stop()


def tune(arm):
    trials = {}
    for position, setting in enumerate(SETTINGS):
        arm.setting = setting
        try:
            arm.build("prime", 0)
            times = []
            for n in range(4):
                value = 200 + position * 10 + n
                arm.edits.change("app-body", value)
                times.append(arm.build("tune", value, marker=f"local_app_{value}_body")["seconds"])
            trials[setting] = times[1:]
            arm.edits.change("app-body", 0)
            arm.build("prime", 0)
        finally:
            arm.stop()
    arm.setting = min(trials, key=lambda name: median(trials[name]))
    arm.warm()
    print("Gradle", trials, arm.setting)
    return trials


def prepare_projects(app, temp):
    source = Path("source").resolve()
    tree = temp / "project"
    os.environ.update(GRADLE_USER_HOME=str(temp / "gradle-home"), TANDOOR_STORE=str(temp / "main-store"),
                      PATH=str(temp / "bin/main") + os.pathsep + os.environ["PATH"])
    if app == "duckduckgo":
        from duckduckgo_build import checkout
        prepare(source, tree, "playDebug")
        gradle = temp / "reference"
        checkout(source, gradle)
    else:
        gradle = source
        if app == "kotlinconf":
            migrate(source, tree)
            # Match PR 118's handling of private preview tooling dependencies.
            for name in ("shared", "ui-components"):
                file = tree / "app" / name / "tandoor.xdl"
                text = file.read_text()
                old = "runtimeOnly [:libs.compose.ui.tooling]"
                if text.count(old) != 1:
                    raise ValueError("unexpected preview dependency")
                file.write_text(text.replace(old, "runtimeClasspath [:libs.compose.ui.tooling]"))
        else:
            shutil.copytree(source, tree, ignore=shutil.ignore_patterns(".git"))
    other = temp / "other"
    shutil.copytree(tree, other, symlinks=True)
    fixtures = [Edits(path, app) for path in (gradle, tree, other)]
    if app == "kotlinconf":
        # Its application has no host test before the fixture. The resolver
        # discovers the test classpath from sources present at lock time.
        run(tree, os.environ, ["tandoor", "lock", PROJECTS[app].module, "--variant", "debug"])
        shutil.copyfile(tree / "tandoor.lock", other / "tandoor.lock")
    return {key: Arm(key, edits, temp) for key, edits in zip(TOOLS, fixtures)}


def ranking(samples):
    table = []
    for case in CASES:
        values = {tool: [s[tool][case]["seconds"] for s in samples] for tool in TOOLS}
        mid = {tool: median(v) for tool, v in values.items()}
        table.append((mid["candidate"] - mid["gradle"] / 2, case, mid, values))
    return sorted(table, reverse=True)


def report(samples):
    print("| Case | Gradle s | Main s | Candidate s | Seconds over half | Candidate vs main |")
    print("|---|---:|---:|---:|---:|---:|")
    for gap, case, mid, values in ranking(samples):
        delta = median((c / m - 1) * 100 for c, m in zip(values["candidate"], values["main"]))
        cells = " | ".join(f"{mid[t]:.3f} ({min(values[t]):.3f}–{max(values[t]):.3f})" for t in TOOLS)
        print(f"| {case} | {cells} | {gap:+.3f} | {delta:+.1f}% |")
    print("\nAll pairs in execution order, seconds. Each cell gives wall time and sampled peak MiB.\n")
    print("| Round | Case | First | Second | Third |")
    print("|---|---|---|---|---|")
    for i, session in enumerate(samples, 1):
        for case in CASES:
            cells = [f'{tool} {rows[case]["seconds"]:.3f} / {rows[case]["peak_mib"]}' for tool, rows in session.items()]
            print(f"| {i} | {case} | " + " | ".join(cells) + " |")


def race():
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("hosted runners only")
    app, runner = os.environ["APP"], int(os.environ["RUNNER_INDEX"])
    temp = Path(os.environ["RUNNER_TEMP"])
    arms = prepare_projects(app, temp)
    for arm in arms.values():
        arm.warm()
    trials = tune(arms["gradle"])
    samples = []
    for r in range(1, 6):
        session = {tool: arms[tool].session(r) for tool in order(r - 1, runner)}
        main, candidate = arms["main"], arms["candidate"]
        for case, digest in main.hashes.items():
            if candidate.hashes[case] != digest:
                raise ValueError("candidate differs from main at " + case)
        main.build("clean", r, clean=True, same="manifest")
        shutil.rmtree(temp / f"clean-{r}")
        samples.append(session)
        result = dict(app=app, runner=runner, main=os.environ["MAIN_SHA"], candidate=os.environ["CANDIDATE_SHA"],
                      tuning=trials, setting=arms["gradle"].setting, samples=samples)
        Path("metrics.json").write_text(json.dumps(result, indent=2) + "\n")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        with redirect_stdout(summary):
            report(samples)


if __name__ == "__main__":
    try:
        race()
    except Exception as error:
        if os.getenv("APP") != "homesafe":
            raise
        sys.exit("HomeSafe race failed (" + type(error).__name__ + ")")
