"""Compare warm Gradle and two Tandoor revisions. Run via engine-local-race.yml."""
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stdout
import json
import hashlib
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


class Arm:
    def __init__(self, tool, edits, temp):
        self.tool, self.root, self.temp = tool, edits.root, temp
        self.edits = edits
        self.project = self.edits.project
        self.setting = "project"
        self.common_ic = False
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
            env = dict(env, TANDOOR_CACHE="off", TANDOOR_OUT=str(self.temp / f"clean-{revision:02d}"))
        print(self.tool, revision, case, flush=True)
        stdout, row = run(self.root, env, args)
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
            if not test and not clean and case.startswith("middle-"):
                print([s for s in data["steps"] if s["step"].endswith("shared kotlin")])
                proof(self, case, data, row)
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
                digest = sha256(apk)
                if self.tool == "main" and (case in local_structure.CASES[3:] or clean):
                    compare_apk(case, apk, Path(env["TANDOOR_OUT"]), data, same)
                if not clean and same and digest != self.hashes[same]:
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
            self.build("prime", 0, offline=False)
            self.build("test", 0, offline=False)
            # The online and offline invocations can have different configuration keys.
            self.build("prime", 0)
            self.build("test", 0)
        finally:
            self.stop()

    def session(self, revision, app_only=False, structural=False):
        e = self.edits
        self.hashes.clear()
        rows = {}
        try:
            rows["restart"] = self.build("restart", revision)
            hot = 50 + revision
            e.change("app-body", hot)
            self.build("warm", revision, marker=f"local_app_{hot}_body")
            rows["unchanged"] = self.build("unchanged", revision, same="warm")
            if structural:
                measured = {}
                for case in local_structure.CASES:
                    e.structure.change(case, revision)
                    measured[case] = self.build(case, revision, marker=local_structure.marker(case, revision))
                    if self.tool == "main" and case == local_structure.CASES[-1]:
                        self.build("verify", local_structure.CASES.index(case) + 1, clean=True, same=case)
                        self.hashes.pop("verify")
                return measured
            e.change("app-body", revision)
            rows["app-body"] = self.build("app-body", revision, marker=f"local_app_{revision}_body")
            e.change("app-body", hot)
            rows["undo"] = self.build("undo", revision, same="warm", marker=f"local_app_{hot}_body")
            if app_only:
                e.change("app-signature", revision)
                rows["app-signature"] = self.build("app-signature", revision, marker=f"local_app_{hot}_body")
                return {case: rows[case] for case in APP_CASES}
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
    other = temp / "otherpr"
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
    fixtures = [Edits(path, app) for path in (gradle, tree, other)]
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
    for case in samples[0]["gradle"]:
        values = {tool: [s[tool][case]["seconds"] for s in samples] for tool in columns(samples)}
        mid = {tool: median(v) for tool, v in values.items()}
        fastest = min(t for k, t in mid.items() if k.startswith("gradle"))
        table.append((mid["candidate"] - fastest / 2, case, mid, values))
    return sorted(table, reverse=True)


def label(case):
    # Keep the original keys for consumers of metrics.json.
    if case.endswith("-body"):
        return case.removesuffix("-body") + "-string"
    return "compose-string" if case == "compose" else case


def report(samples):
    tools = columns(samples)
    print("| Case | " + " | ".join(t + " s" for t in tools) + " | Seconds over half | Candidate vs main |")
    print("|---|" + "---:|" * (len(tools) + 2))
    for gap, case, mid, values in ranking(samples):
        delta = median((c / m - 1) * 100 for c, m in zip(values["candidate"], values["main"]))
        cells = " | ".join(f"{mid[t]:.3f} ({min(values[t]):.3f}–{max(values[t]):.3f})" for t in tools)
        print(f"| {label(case)} | {cells} | {gap:+.3f} | {delta:+.1f}% |")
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
    assert app == "kotlinconf" and structural
    local_structure.CASES = local_structure.CASES[:6]
    arm = arms["main"]
    # Same signing environment for every Tandoor command, including --once.
    environment = arm.env.copy()
    inspect_locations(arm, "initial")
    arm.warm()
    inspect_locations(arm, "Tandoor")
    samples = {"main":arm.session(1,structural=True)}
    inspect_locations(arm, "before-Gradle")
    gradle = arms["gradle-ic"]
    assert all(arm.env.get(k) == gradle.env.get(k) for k in SIGN_ENV)
    try:
        gradle.build("prime",0,offline=False)
    finally:
        gradle.stop()
    assert arm.env == environment
    inspect_locations(arm, "after-Gradle")
    arm.build("clean", 1, clean=True, same=local_structure.CASES[-1])
    arm.build("repeat", 2, clean=True, same=local_structure.CASES[-1])
    inspect_locations(arm, "final")
    assert arm.env == environment
    assert arm.hashes["repeat"] == arm.hashes["clean"]
    Path("metrics.json").write_text(json.dumps(samples, indent=2))
    print("Signed differences",errors)
    assert signers["verify"] == signers[local_structure.CASES[-1]]
    assert signers["repeat"] == signers["clean"]
    assert signers["verify"][1] == signers["clean"][1]
    assert not errors or signers["verify"][0] != signers["clean"][0]


SIGN_ENV = ("ANDROID_USER_HOME","ANDROID_PREFS_ROOT","ANDROID_SDK_HOME","TEST_TMPDIR","XDG_CONFIG_HOME","HOME")
last_locations = {}
def inspect_locations(arm, stage):
    locations = {key:Path(arm.env[key])/("" if key=="ANDROID_USER_HOME" else ".android") for key in SIGN_ENV if arm.env.get(key)}
    locations["HOME/.config"] = Path(arm.env["HOME"])/".config/.android"
    states = {}
    for key, directory in locations.items():
        file = directory/"debug.keystore"
        old = last_locations.get(key)
        if file.is_file():
            info = file.stat()
            current = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)
            states[key] = "unchanged" if current == old else ("created" if old is None else "modified")
            last_locations[key] = current
        else:
            states[key] = "absent"
            last_locations.pop(key,None)
        if key == "XDG_CONFIG_HOME":
            states["XDG_AVD_files"] = any(p.is_file() for p in (directory/"avd").rglob("*"))
            states["XDG_is_HOME_config"] = directory == locations["HOME/.config"]
    print("Debug keystore locations",stage,states,flush=True)


snapshots = {}
errors = []
def identity(apk):
    import struct
    tool = Path(os.environ["ANDROID_HOME"])/"build-tools/36.0.0/apksigner"
    verify = subprocess.check_output([tool,"verify","--print-certs",str(apk)],text=True)
    cert, = re.findall(r"Signer #1 certificate SHA-256 digest: ([a-f0-9]+)",verify)
    data = bytearray(apk.read_bytes())
    end = data.rindex(b"PK\x05\x06")
    directory = struct.unpack_from("<I",data,end+16)[0]
    assert data[directory-16:directory] == b"APK Sig Block 42"
    first = directory - 8 - struct.unpack_from("<Q",data,directory-24)[0]
    assert first >= 0 and struct.unpack_from("<Q",data,first)[0] == directory-first-8
    struct.pack_into("<I",data,end+16,first)
    return cert,hashlib.sha256(data[:first]+data[directory:]).hexdigest()


signers = {}
def compare_apk(case, apk, out, data, same):
    current = identity(apk)
    if same:
        print("Signing evidence",case,"same cert",signers[same][0] == current[0],"identical outside signature",signers[same][1] == current[1],flush=True)
    signers[case] = current
    with ZipFile(apk) as z:
        entries = {n:hashlib.sha256(z.read(n)).hexdigest() for n in z.namelist()}
        order = z.namelist()
    classes = {str(p.relative_to(out)):sha256(p) for p in out.glob("debug/**/kotlin/**/*") if p.is_file() and "ic" not in p.parts}
    names = {str(p.relative_to(out)):hashlib.sha256(p.read_bytes().replace(os.fsencode(out), b"#OUT#")).hexdigest()
             for p in out.glob("debug/**/names") if p.is_file()}
    dex = {str(p.relative_to(out)):sha256(p) for p in out.glob("debug/**/*.dex") if p.is_file()}
    warns = [json.dumps(w,sort_keys=True).replace(str(out), "#OUT#") for w in data["warnings"]]
    print("Checkpoint", case, same, sha256(apk),len(entries),len(classes),len(names),len(dex),len(warns))
    if not same:
        snapshots[case] = (sha256(apk), entries, order, classes, names, dex, warns)
        return
    digest, previous, seq, oldclasses, oldnames, olddex, oldwarns = snapshots[same]
    print("Signed equality", same, digest == sha256(apk), "order", seq == order,"warnings",warns == oldwarns)
    if digest != sha256(apk): errors.append((case,same))
    for title,old,new in (("zip",previous,entries), ("classes",oldclasses,classes), ("names",oldnames,names),("dex",olddex,dex)):
        changed = sorted(k for k in old.keys() | new.keys() if old.get(k) != new.get(k))
        print("Diff", title, len(changed), changed[:14])
    if oldwarns != warns:
        import difflib
        print("Warning changes",sum(a!=b for a,b in zip(warns, oldwarns)), "of",len(warns),len(oldwarns))
        for old,new in zip(oldwarns,warns):
            if old != new:
                print("First changed warning", [line for line in difflib.ndiff(json.loads(old)["message"].splitlines(),json.loads(new)["message"].splitlines()) if line.startswith(("+ ","- "))][:8])
                break
    print("Control steps", [s for s in data["steps"] if s["step"].endswith((" kotlin"," dex"))],flush=True)


def parse(path):
    import struct
    rows = {}
    with path.open("rb") as f:
        while data := f.read(2):
            n, = struct.unpack(">H", data)
            name = f.read(n).decode("utf-8")
            count, = struct.unpack(">i", f.read(4))
            rows[name] = set(struct.unpack(f">{count}q", f.read(8 * count))) if count > 0 else set()
    return rows


controls = {}
def proof(arm, case, data, row):
    out = Path(arm.env["TANDOOR_OUT"])
    base = out / "debug/app/shared"
    def tree(folder):
        return {str(p.relative_to(folder)): sha256(p) for p in folder.rglob("*") if p.is_file()}
    def normalized(blob):
        return blob.replace(os.fsencode(out), b"#OUT#").replace(os.fsencode(arm.root), b"#ROOT#")
    record = dict(names=normalized((base / "names").read_bytes()), classes=tree(base / "kotlin"),
                  warnings=normalized(json.dumps(data["warnings"]).encode()), apk=sha256(arm.root / data["apk"]))
    if arm.tool == "main":
        controls[case] = record
        return
    print("Whole results vs control", {k: record[k] == v for k, v in controls[case].items()})
    if not (base / "proof/names").exists():
        print("No trial", [p.name for p in base.iterdir()])
        return
    before, partial, full = (parse(base / name) for name in ("proof/before", "proof/names", "names"))
    labels = {int(h): name for line in (base / "dictionary").read_text().splitlines() if " " in line for h, name in [line.split(" ", 1)] if h.lstrip("-").isdigit()}
    shared = set.intersection(*before.values())
    print("Empty rows", [Path(p).name for p,v in full.items() if not v])
    for fragment in ("androidMain","commonMain","nonWebMain"):
        group = [v for k,v in full.items() if "/"+fragment+"/" in k and v]
        print("Fragment overlap", fragment, len(group),len(set.intersection(*group)) if group else None)
    def render(keys):
        return sorted(str(labels.get(k,k)) for k in keys)[:75]
    print("Rows", len(full), "empty", sum(not r for r in full.values()), "shared", len(shared), render(shared))
    for which in ("partial", "full"):
        tracked = (base / (which + "-tracked")).read_text().splitlines()
        print(which, len(tracked), "tracked", [Path(t).name for t in tracked[:6]], "global", sorted((base / (which + "-globals")).read_text().splitlines())[:75])
    for title, earlier in [("partial",partial), ("before",before)]:
        diff = [k for k in full if earlier.get(k) != full[k]]
        print(title, "vs whole", len(diff))
        for k in diff[:8]:
            print(Path(k).name, "missing", render(full[k] - earlier.get(k,set())), "extra", render(earlier.get(k,set()) - full[k]))
    classes = tree(base / "proof/kotlin")
    bad = [k for k in classes.keys() | record["classes"].keys() if classes.get(k) != record["classes"].get(k)]
    print(len(classes), "trial files, mismatched", len(bad), bad[:8], flush=True)
    shutil.rmtree(base / "proof")


if __name__ == "__main__":
    try:
        race()
    except Exception as error:
        if os.getenv("APP") != "homesafe":
            raise
        sys.exit("HomeSafe race failed (" + type(error).__name__ + ")")
