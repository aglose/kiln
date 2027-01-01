"""Compare warm Gradle and two Tandoor revisions. Run via engine-local-race.yml."""
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stdout
import gzip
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
from zipfile import ZipFile

from duckduckgo_build import passed, prepare
from duckduckgo_profile import sha256
from kotlinconf_migrate import migrate
from local_edits import CASES, Edits, PROJECTS
import local_structure

TOOLS = ("gradle", "main", "candidate")
APP_CASES = ("app-body", "undo", "app-signature")
SMALL = os.getenv("SMALL") == "true"
# Compare the project's normal Kotlin daemon with the clean race's larger
# single heap. Keep tiered compilation enabled for long-lived daemons.
SETTINGS = {
    "project": [],
    "6g": ["-Dorg.gradle.jvmargs=-Xmx6g -XX:+UseParallelGC -XX:ReservedCodeCacheSize=512m -Dfile.encoding=UTF-8",
           "-Pkotlin.compiler.execution.strategy=in-process"],
}


def order(index, runner, tools=TOOLS):
    return tools[::1 if (index + runner) % 2 == 0 else -1]


def command(p, tool, setting, test, offline, *, common_ic=False):
    if tool == "gradle":
        target = [p.test_module + ":" + p.test_task, "--tests", "localrace.MessageTest"] if test else [
            p.module + ":assemble" + p.variant[0].upper() + p.variant[1:]]
        return ["./gradlew", "--daemon", "--parallel", "--configuration-cache", "--build-cache", "--no-scan",
                "--console=plain", f"--max-workers={2 if SMALL else 4}", "-Pkotlin.incremental=true", "-Dpts.enabled=false",
                *(["-Pkotlin.jvm.enableIncrementalCompilationOfCommonSources=true"] if common_ic else []),
                *SETTINGS[setting], *(["--offline"] if offline else []), *target]
    target = ["test", p.test_module, "--only", "localrace.MessageTest"] if test else ["build", p.module]
    return ["tandoor", *target, "--variant", p.variant, "--locked", "--json", *(["--offline"] if offline else [])]


def build_rss():
    # Each job owns its hosted runner. Include the compiler daemons as well
    # as the CLI processes, but ignore zombies that hold no memory.
    rows = subprocess.check_output(["ps", "-eo", "comm=,rss="], text=True, timeout=10)
    return sum(int(size) for name, size in (line.rsplit(None, 1) for line in rows.splitlines())
               if name.strip() in {"java", "tandoor", "aapt2", "kotlinc"})


def settle():
    # Both stop commands can return before their child JVMs leave. Keep
    # that tail out of the next tool's startup time and peak RSS.
    deadline = time.monotonic() + 90
    while build_rss():
        if time.monotonic() >= deadline:
            raise RuntimeError("previous worker still running")
        time.sleep(0.25)


def sample(done):
    peak, free = 0, float("inf")
    while True:
        rss = build_rss()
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


def check_test(directory, revision):
    # Both sides report a directory. Inspect all of its suites so a second
    # test class or a skipped test cannot quietly enter a sample.
    if passed(directory) != [("localrace.MessageTest", f"revision{revision}")]:
        raise ValueError("wrong test selection or stale result")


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


def app_profile(steps):
    # Classify the engine's decision without retaining paths or source text.
    reasons = {
        "full compilation after Metro lookup check": "retry",
        "full compilation for module-wide Metro lookups": "full-metro",
        "full compilation for generated Kotlin delegation": "full-delegation",
        "incremental Kotlin for Metro body edit": "incremental-body",
        "incremental Kotlin for Metro reference change": "incremental-reference",
        "restored previous": "restored",
        "restored from": "cache",
    }
    result = {}
    for step in steps:
        if step["step"] in (":app kotlin", ":app ksp"):
            name = step["step"].split()[-1]
            mode = next((label for key, label in reasons.items() if key in step["why"]), "other")
            result[name] = dict(mode=mode, seconds=step["seconds"])
    return result



def diagnostic_order(message):
    if "[Metro/SuspiciousUnusedMultibinding]" not in message:
        return message

    def order_maps(match):
        items = match[1].replace("\n        ", " ")
        if not re.fullmatch(r"Map<Int, \w+>(?:, Map<Int, \w+>)*", items):
            return match[0]
        return "  note: similar multibindings: " + ", ".join(sorted(re.findall(r"Map<Int, \w+>", items)))
    return re.sub(r"(?m)^  note: similar multibindings: (.*(?:\n        \S.*)*)", order_maps, message)


def check_warnings(failures, label, left, right):
    # Full comparisons drive the result. The secondary comparison only helps
    # pinpoint variations in Metro's suggestions across independent JVMs.
    if left == right:
        print("Exact warnings", label, len(left), flush=True)
        return
    failures.append(label)
    a, b = Counter(left), Counter(right)
    def diagnostic(warnings):
        rows = [json.loads(line) for line in warnings]
        for row in rows:
            row["message"] = diagnostic_order(row["message"])
        return sorted(json.dumps(row, sort_keys=True) for row in rows)
    record = dict(label=label, left=list((a - b).elements()), right=list((b - a).elements()),
                  same_after_sorting_suggestions=diagnostic(left) == diagnostic(right))
    with Path("differences.jsonl").open("a") as out:
        print(json.dumps(record), file=out)
    print("RAW WARNING MISMATCH", label, len(record["left"]), len(record["right"]),
          "diagnostic only, same after ordering suggestions", record["same_after_sorting_suggestions"], flush=True)


class Arm:
    def __init__(self, tool, edits, temp):
        self.tool, self.root, self.temp = tool, edits.root, temp
        self.edits = edits
        self.project = self.edits.project
        self.setting = "project"
        self.common_ic = False
        slot = {"main": "main", "candidate": "test", "gradle": "gradle"}[tool]
        if os.getenv("REVERSE") == "true":
            slot = {"main": "test", "test": "main", "gradle": "gradle"}[slot]
        self.env = dict(os.environ, TANDOOR_CACHE="on", TANDOOR_STORE=str(temp / (slot + "-store")),
                        XDG_RUNTIME_DIR=str(temp / slot), TANDOOR_STRICT_IMPORT="1")
        self.env.pop("CI", None)
        if tool != "gradle":
            # A private runtime path makes it possible to verify continuity of
            # the server between requests, including the very short no-op.
            self.runtime = Path(self.env["XDG_RUNTIME_DIR"])
            self.runtime.mkdir(mode=0o700)
            self.socket = None
            self.env["PATH"] = str(temp / "bin" / tool) + os.pathsep + self.env["PATH"]
            self.env["TANDOOR_OUT"] = str(temp / (slot + "-out"))
        self.lock = None if tool == "gradle" else (self.root / "tandoor.lock").read_bytes()
        self.hashes = {}
        self.raw = {}
        self.warnings = {}
        self.app_warnings = {}

    def stop(self):
        args = ["./gradlew", "--stop"] if self.tool == "gradle" else ["tandoor", "stop"]
        subprocess.run(args, cwd=self.root, env=self.env, capture_output=True, check=True, timeout=120)
        settle()
        if self.tool != "gradle":
            self.socket = None

    def build(self, case, revision, *, offline=True, clean=False, marker=None, same=None):
        test = case == "test"
        p = self.project
        args = command(p, self.tool, self.setting, test, offline, common_ic=self.common_ic)
        env = self.env
        if clean:
            args.append("--once")
            env = dict(env, TANDOOR_CACHE="off", TANDOOR_OUT=str(self.temp / f"clean-{revision}"))
        print(self.tool, revision, case, flush=True)
        def snapshots():
            folder = Path(env["TANDOOR_OUT"]) / p.variant / "snapshots"
            return {f.name: (st.st_ino, st.st_mtime_ns) for f in folder.glob("*.snap") if (st := f.stat())}
        returning = self.tool != "gradle" and case in ("return-clean", "undo", "seed-b", "seed-a", "branch")
        if returning:
            before = snapshots()
        stdout, row = run(self.root, env, args)
        if returning:
            after = snapshots()
            row["rewritten_snapshots"] = sum(before.get(k) != v for k, v in after.items())
            assert before and after
        if self.tool == "gradle":
            if offline and revision and case != "prime" and not any(
                    msg in stdout for msg in (b"Reusing configuration cache", b"Configuration cache entry reused")):
                raise ValueError("Gradle configuration was not reused")
            if revision and case not in ("prime", "restart") and b"Starting a Gradle Daemon" in stdout:
                raise ValueError("lost Gradle daemon")
            if test:
                folder = self.root / p.test_dir / "build/test-results" / p.test_task
                check_test(folder, revision)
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
                if SMALL and (data["settings"]["threads"] != 2 or data["settings"]["memoryMiB"] != 8192):
                    raise ValueError("unexpected small runner limits")
                row["steps"] = profile(data["steps"])
                if self.edits.app == "duckduckgo":
                    row["app"] = app_profile(data["steps"])
                def normalize(w):
                    line = json.dumps(w, sort_keys=True)
                    for old, new in [(str(self.root), "$ROOT"), (env["TANDOOR_OUT"], "$OUT"),
                                     (env["TANDOOR_STORE"], "$STORE"), (env["XDG_RUNTIME_DIR"], "$RUNTIME")]:
                        line = line.replace(old, new)
                    return line
                with gzip.open("raw-warnings.jsonl.gz", "at") as f:
                    print(json.dumps(dict(tool=self.tool, revision=revision, case=case, warnings=data["warnings"])), file=f)
                self.raw[case] = [json.dumps(w, sort_keys=True) for w in data["warnings"]]
                self.warnings[case] = sorted(map(normalize, data["warnings"]))
                self.app_warnings[case] = sorted(normalize(w) for w in data["warnings"]
                    if (w["file"] or "").removeprefix(str(self.root) + "/").startswith("app/src/")
                    and w["file"].endswith(".kt"))
                row["warnings"] = len(self.warnings[case])
                row["app_warnings"] = len(self.app_warnings[case])
                digest = sha256(apk)
                if same and digest != self.hashes[same]:
                    raise ValueError("wrong restored or clean APK")
                self.hashes[case] = digest
        if case.endswith("-signature"):
            # A change in the boxed parameter type must change the packaged DEX.
            previous = self.previous_dex
            if dex_digest(apk) == previous:
                raise ValueError("signature edit left DEX unchanged")
        if case in ("undo", "low-body", "app-signature", "middle-signature"):
            self.previous_dex = dex_digest(apk)
        if marker:
            check_marker(apk, marker, r"classes\d*\.dex")
        if case == "manifest":
            check_marker(apk, f"rev_{revision}", "AndroidManifest.xml")
        if case in ("value", "new-resource", "branch"):
            key = f"local_new_{revision}" if case == "new-resource" else f"value_{revision + (100 if case == 'branch' else 0)}"
            check_marker(apk, key, "resources.arsc")
        print(row, flush=True)
        return row

    def warm(self):
        try:
            self.build("initial", 0, offline=False)
            if self.tool != "gradle":
                self.edits.change("app-body", 80)
                self.build("probe", 80, marker="local_app_80_body")
                self.edits.change("app-body", 0)
                self.build("return-clean", 0, same="initial", marker="local_app_0_body")
            # The online and offline invocations can have different configuration keys.
            self.build("prime", 0)
        finally:
            self.stop()

    def session(self, revision, app_only=False, structural=False, returns=False):
        e = self.edits
        self.hashes.clear()
        rows = {}
        try:
            rows["restart"] = self.build("restart", revision)
            hot = 50 + revision
            e.change("app-body", hot)
            self.build("warm", revision, marker=f"local_app_{hot}_body")
            if returns:
                unchanged = [self.build("unchanged", revision, same="warm") for _ in range(5)]
                rows["unchanged"] = dict(sorted(unchanged, key=lambda r: r["seconds"])[2],
                                         all_seconds=[r["seconds"] for r in unchanged])
            else:
                rows["unchanged"] = self.build("unchanged", revision, same="warm")
            if structural:
                measured = {}
                for case in local_structure.CASES:
                    e.structure.change(case, revision)
                    measured[case] = self.build(case, revision, marker=local_structure.marker(case, revision))
                return measured
            e.change("app-body", revision)
            rows["app-body"] = self.build("app-body", revision, marker=f"local_app_{revision}_body")
            e.change("app-body", hot)
            rows["undo"] = self.build("undo", revision, same="warm", marker=f"local_app_{hot}_body")
            if app_only and not returns:
                e.change("app-signature", revision)
                rows["app-signature"] = self.build("app-signature", revision, marker=f"local_app_{hot}_body")
                return {case: rows[case] for case in APP_CASES}
            with TemporaryDirectory(dir=self.temp) as tmp:
                switch = e.branches(Path(tmp) / "branches", revision)
                redo = self.build("seed-b", revision, marker=f"local_app_{revision}_body")
                if returns: rows["redo"] = redo
                switch("a")
                self.build("seed-a", revision, same="warm", marker=f"local_app_{hot}_body")
                switch("b")
                rows["branch"] = self.build("branch", revision, same="seed-b", marker=f"local_app_{revision}_body")
            if returns: return rows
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


def import_duckduckgo(source, tree):
    for attempt in range(3):
        try:
            prepare(source, tree, "playDebug")
            return
        except RuntimeError as error:
            if "HTTP 429" not in str(error) or attempt == 2:
                raise
            # Keep downloaded files but never reuse a partial migration.
            shutil.rmtree(tree)
            print("Maven rate limit during setup, waiting before a fresh import")
            time.sleep(90 * (attempt + 1))


def prepare_projects(app, temp, structural=False):
    source = Path("source").resolve()
    tree = temp / "project"
    home = "ddg-gradle" if app == "duckduckgo" else "gradle-home"
    os.environ.update(GRADLE_USER_HOME=str(temp / home), TANDOOR_STORE=str(temp / "main-store"),
                      PATH=str(temp / "bin/main") + os.pathsep + os.environ["PATH"])
    if app == "duckduckgo":
        from duckduckgo_build import checkout
        import_duckduckgo(source, tree)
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
    other = temp / "replica"
    shutil.copytree(tree, other, symlinks=True)
    extra = {}
    if structural and app in ("kotlinconf", "homesafe"):
        for name in ("gradle-project", "gradle-ic"):
            copy = temp / name
            shutil.copytree(gradle, copy, symlinks=True)
            edits = Edits(copy, app)
            edits.structure = local_structure.StructuralEdits(edits)
            arm = Arm("gradle", edits, temp)
            arm.common_ic = name == "gradle-ic"
            arm.env["GRADLE_USER_HOME"] = str(temp / (name + "-home"))
            extra[name] = arm
    roots = (other, tree) if os.getenv("REVERSE") == "true" else (tree, other)
    fixtures = [Edits(path, app) for path in (gradle, *roots)]
    if structural:
        for edits in fixtures:
            edits.structure = local_structure.StructuralEdits(edits)
    if app == "kotlinconf":
        # Its application has no host test before the fixture. The resolver
        # discovers the test classpath from sources present at lock time.
        run(tree, os.environ, ["tandoor", "lock", PROJECTS[app].module, "--variant", "debug"])
        shutil.copyfile(tree / "tandoor.lock", other / "tandoor.lock")
    return {key: Arm(key, edits, temp) for key, edits in zip(TOOLS, fixtures)} | extra


def columns(samples):
    return tuple(t for t in ("gradle-project", "gradle", "gradle-ic", "main", "candidate") if t in samples[0])


def ranking(samples):
    table = []
    tools = columns(samples)
    cases = samples[0]["gradle"].keys()
    for session in samples:
        if set(session) != set(tools) or any(rows.keys() != cases for rows in session.values()):
            raise ValueError("incomplete race round")
    for case in cases:
        values = {tool: [s[tool][case]["seconds"] for s in samples] for tool in tools}
        mid = {tool: median(v) for tool, v in values.items()}
        fastest = min((k for k in tools if k.startswith("gradle")), key=mid.get)
        table.append((mid["candidate"] - mid[fastest] / 4, case, mid, values, fastest))
    return sorted(table, reverse=True)


def label(case):
    # Keep the original keys for consumers of metrics.json.
    if case.endswith("-body"):
        return case.removesuffix("-body") + "-string"
    return "compose-string" if case == "compose" else case


def report(samples, app=None):
    tools = columns(samples)
    if app == "homesafe":
        print("HomeSafe enables Compose stability analysis in Gradle only. Treat these timings as different workloads.\n")
    print("The target is 25% of the fastest Gradle median for each edit. Positive gaps are seconds still to save. "
          "Pairs use that same Gradle configuration in every round.\n")
    print("| Case | " + " | ".join(t + " s" for t in tools) + " | Reference | Target s | Gap s | Pairs at target | Candidate vs main |")
    print("|---|" + "---:|" * len(tools) + "---|---:|---:|---:|---:|")
    for gap, case, mid, values, fastest in ranking(samples):
        hits = sum(c <= g / 4 for c, g in zip(values["candidate"], values[fastest]))
        delta = median((c / m - 1) * 100 for c, m in zip(values["candidate"], values["main"]))
        cells = " | ".join(f"{mid[t]:.3f} ({min(values[t]):.3f}–{max(values[t]):.3f})" for t in tools)
        print(f"| {label(case)} | {cells} | {fastest} | {mid[fastest] / 4:.3f} | {gap:+.3f} | {hits}/{len(samples)} | {delta:+.1f}% |")
    print("\nAll pairs in execution order, seconds. Each cell gives wall time and sampled peak MiB.\n")
    print("| Round | Case | " + " | ".join(f"Run {n+1}" for n in range(len(tools))) + " |")
    print("|---|---|" + "---|" * len(tools))
    for i, session in enumerate(samples, 1):
        for case in session["gradle"]:
            cells = [f'{tool} {rows[case]["seconds"]:.3f} / {rows[case]["peak_mib"]}' for tool, rows in session.items()]
            print(f"| {i} | {label(case)} | " + " | ".join(cells) + " |")


def race():
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("hosted runners only")
    app, runner = os.environ["APP"], int(os.environ["RUNNER_INDEX"])
    temp = Path(os.environ["RUNNER_TEMP"])
    app_only = os.getenv("APP_ONLY") == "true"
    structural = os.getenv("STRUCTURAL") == "true"
    if app_only and structural:
        raise ValueError("choose one focused suite")
    arms = prepare_projects(app, temp, structural)
    assert app == "duckduckgo" and not structural and app_only
    if app_only:
        del arms["gradle"]
    for arm in arms.values():
        arm.warm()
    trials = None if app_only else tune(arms["gradle"])
    tools = columns([arms])
    samples = []
    reverse = os.getenv("REVERSE") == "true"
    final = "branch"
    failures = []
    Path("differences.jsonl").touch()
    for name, arm in arms.items():
        assert arm.app_warnings["initial"]
        check_warnings(failures, f"{name} initial clean vs undo app Kotlin",
                       arm.app_warnings["initial"], arm.app_warnings["return-clean"])
    assert arms["main"].hashes == arms["candidate"].hashes
    for case in ("initial", "probe", "return-clean"):
        check_warnings(failures, f"both tools {case}", arms["main"].warnings[case], arms["candidate"].warnings[case])
    for r in range(1, 3):
        session = {tool: arms[tool].session(r, app_only, structural, returns=True) for tool in order(r - 1, runner + reverse, tools)}
        main, candidate = arms["main"], arms["candidate"]
        for case, digest in main.hashes.items():
            if candidate.hashes[case] != digest:
                raise ValueError("candidate differs from main at " + case)
            check_warnings(failures, f"round {r} both tools {case}", main.warnings[case], candidate.warnings[case])
        for name, arm in arms.items():
            for case, original in (("undo", "warm"), ("seed-b", "app-body"), ("seed-a", "warm"), ("branch", "seed-b")):
                assert arm.raw[original]
                check_warnings(failures, f"round {r} {name} {original} vs {case}", arm.raw[original], arm.raw[case])
        if r == 2:
            main.build("clean", r, clean=True, same=final)
            assert main.app_warnings["clean"]
            for name, arm in arms.items():
                for case in ("undo", "seed-b", "seed-a", "branch"):
                    check_warnings(failures, f"round {r} clean vs {name} {case} app Kotlin",
                                   main.app_warnings["clean"], arm.app_warnings[case])
            print("Signed clean APK matches", r, flush=True)
            shutil.rmtree(temp / f"clean-{r}")
        samples.append(session)
        result = dict(app=app, runner=runner, small=SMALL, reverse=reverse, app_only=app_only, structural=structural,
                      main=os.environ["MAIN_SHA"], candidate=os.environ["CANDIDATE_SHA"],
                      tuning=trials, setting=None if app_only else arms["gradle"].setting, samples=samples, failures=failures)
        Path("metrics.json").write_text(json.dumps(result, indent=2) + "\n")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        with redirect_stdout(summary):
            print(samples) if app_only else report(samples, app)
    assert not failures, failures


if __name__ == "__main__":
    try:
        race()
    except Exception as error:
        if os.getenv("APP") != "homesafe":
            raise
        sys.exit("HomeSafe race failed (" + type(error).__name__ + ")")
