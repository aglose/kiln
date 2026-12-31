"""Race Gradle and Tandoor on one hosted runner, always from a clean project. See ../HOSTED-BENCHMARKS.md, "Clean race".

The workflow engine-clean-race.yml calls the commands below. `offline` needs one step. For a fresh CI job each build takes the
steps `begin`, those that restore a cache, and `finish`, because actions restore the caches as they do in any project.

    clean_race.py plan                       the jobs for APP, CASES, KIND and RUNNERS
    clean_race.py probe ENGINE_CHECKOUT      let a second engine write down which step waits for which
    clean_race.py prepare                    sources, keys and the SDK, outside of all measurements
    clean_race.py offline                    kind "offline", all pairs and one profile of each tool
    clean_race.py tune                       Gradle against itself with other settings
    clean_race.py begin|finish TOOL PAIR CACHE   kind "job", one build
    clean_race.py seed                       fill both caches with what CASES of APP need
    clean_race.py report FOLDER              tables from the metrics of all jobs
    clean_race.py caches LIST SINCE BRANCH FILLED  which caches this run made, to delete them

Only fixed labels, numbers, hashes, and names of steps and tasks of the two public apps leave the runner.
"""
from collections import Counter, defaultdict
from hashlib import sha256
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import pickle
import re
import shutil
import signal
from statistics import median
import subprocess
import sys
from threading import Event, Thread
import time
from xml.etree import ElementTree
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
RACE = Path("/home/runner/race")
HOME, STORE, NOTHING, APP, OUT = (RACE / n for n in ("home", "store", "nothing", "app", "out"))
TOOLS = ("gradle", "tandoor")
PAIRS = {"offline": 3, "job": 2}
CACHES = ("none", "usual")
# What Tandoor's store has from libraries: downloads by checksum, unpacked, or converted. The rest can come from the app's own modules.
LIBRARIES = ("files", "aar", "aapt2", "resources", "dex", "synthetics", "desugaring", "desugared", "library-r", "snapshots", "compiler-plugins", "worker")
HOMESAFE, KOTLINCONF = "homesafe", "kotlinconf"

# Case: Gradle's task, Tandoor's variant, whether R8 runs.
CASES = {
    HOMESAFE: {
        "debug": (":androidApp:assembleDebug", "debug", False),
        "optimized": (":androidApp:assembleBenchmarkRelease", "benchmarkRelease", True),
        "bundle": (":androidApp:bundleRelease", "release", True),
        "lint": (":androidApp:lintDebug", "debug", False),
        "stability": (":androidApp:assembleDebug", "debug", False),
    },
    KOTLINCONF: {
        "debug": (":app:androidApp:assembleDebug", "debug", False),
        "optimized": (":app:androidApp:assembleRelease", "release", True),
        "bundle": (":app:androidApp:bundleRelease", "release", True),
        "lint": (":app:androidApp:lintDebug", "debug", False),
    },
}
MODULE = {HOMESAFE: ":androidApp", KOTLINCONF: ":app:androidApp"}
FOLDER = {HOMESAFE: "androidApp", KOTLINCONF: "app/androidApp"}
SDK = {
    HOMESAFE: ["platforms;android-36", "platforms;android-37.0", "build-tools;36.0.0", "build-tools;37.0.0", "ndk;28.2.13676358"],
    KOTLINCONF: ["platforms;android-36", "platforms;android-37.2", "build-tools;36.0.0"],
}
LINT_SDK = "cmdline-tools;24.0"
# The Android plugin checks a release build for fatal lint findings unless told not to. HomeSafe tells it, KotlinConf does not.
# It always writes lint's XML, which the check of the outputs reads. And KotlinConf keeps the preview tools of its libraries to themselves.
TOOLING = "[:libs.compose.ui.tooling]"
KOTLINCONF_LINES = [
    ("app/androidApp/tandoor.xdl", "androidApplication {\n", "androidApplication {\n  lint { checkReleaseBuilds true, xmlReport true }\n"),
    *((f"app/{name}/tandoor.xdl", f"runtimeOnly {TOOLING}", f"runtimeClasspath {TOOLING}") for name in ("shared", "ui-components")),
]

# Each is Gradle with four workers, parallel projects and the project's own configuration cache. `tune` races them.
PARALLEL = "-XX:+UseParallelGC -Dfile.encoding=UTF-8"
IN_PROCESS = "-Pkotlin.compiler.execution.strategy=in-process"
# Tandoor gives its own JVM as much room for compiled code. With less, one JVM for Kotlin and R8 runs out of it.
ROOM = "-XX:ReservedCodeCacheSize=512m"
GRADLE = {
    "project": [],
    "6g": [f"-Dorg.gradle.jvmargs=-Xmx6g {PARALLEL}"],
    "6g, Kotlin inside": [f"-Dorg.gradle.jvmargs=-Xmx6g {PARALLEL}", IN_PROCESS],
    "6g, Kotlin inside, room": [f"-Dorg.gradle.jvmargs=-Xmx6g {ROOM} {PARALLEL}", IN_PROCESS],
    # What Tandoor does itself: the quick compiler for Kotlin, the thorough one for R8, in JVMs of their own.
    "6g, Kotlin daemon with C1": [f"-Dorg.gradle.jvmargs=-Xmx6g {ROOM} {PARALLEL}", f"-Pkotlin.daemon.jvmargs=-Xmx4g {ROOM} -XX:TieredStopAtLevel=1 {PARALLEL}"],
    "6g, Kotlin inside, room, C1": [f"-Dorg.gradle.jvmargs=-Xmx6g {ROOM} -XX:TieredStopAtLevel=1 {PARALLEL}", IN_PROCESS],
}
# The fastest of them for each case, by `tune`. Where much runs besides Kotlin, HomeSafe's lint and R8 repay the thorough compiler.
CHOSEN = {(app, case): "6g, Kotlin inside, room, C1" for app in CASES for case in CASES[app]}
CHOSEN |= {(HOMESAFE, case): "6g, Kotlin daemon with C1" for case in ("lint", "optimized", "bundle")}

# What the time of a step mostly is. The first six are programs that both tools run.
KINDS = {
    "kotlin": "Kotlin", "ksp": "Kotlin", "javac": "javac", "shrink": "R8",
    "dex": "D8", "library dex": "D8", "R dex": "D8", "one dex": "D8", "fixed dex": "D8", "global synthetics": "D8",
    "link": "aapt2", "library resources": "aapt2", "bundle resources": "aapt2", "small resources": "aapt2", "lint": "lint",
}


class Failed(Exception):
    """Holds a fixed text and numbers only."""


def order(index):
    return TOOLS if index % 2 == 0 else TOOLS[::-1]


def schedule(pairs, runner):
    """Neighbouring builds make a pair. Who starts changes with every pair and every runner."""
    return [(pair + 1, tool) for pair in range(pairs) for tool in order(pair + runner)]


def lints(app, case):
    return case == "lint" or app == KOTLINCONF and CASES[app][case][2]


def config():
    app, case = os.environ["APP"], os.environ["CASE"]
    task, variant, small = CASES[app][case]
    return app, case, task, variant, small


# ---- the machine

def sdk_folders(sdk):
    return {p for kind in ("platforms", "build-tools", "cmdline-tools", "ndk", "cmake", "sources") for p in (sdk / kind).glob("*")}


def reset_sdk():
    """Back to the packages that the runner image came with."""
    sdk = Path(os.environ["ANDROID_HOME"])
    for folder in sdk_folders(sdk) - {Path(p) for p in json.loads((RACE / "sdk.json").read_text())}:
        shutil.rmtree(folder)


def install_sdk(packages):
    run(HERE, dict(os.environ), [sys.executable, HERE / "install_sdk.py", *packages], "SDK packages")


def wipe(*folders):
    for folder in folders:
        shutil.rmtree(folder, ignore_errors=True)
        if folder.exists():
            raise Failed("a folder could not be emptied")


def gradle_home():
    return Path(os.environ["GRADLE_USER_HOME"])


def forget_derived():
    """Only downloads stay: for Gradle its distribution, modules and native compilers, for Tandoor its files by checksum."""
    home = gradle_home()
    for entry in [*home.glob("*"), *(home / "caches").glob("*")]:
        if entry.name in ("wrapper", "caches", "modules-2", "jdks"):
            continue
        shutil.rmtree(entry) if entry.is_dir() else entry.unlink()
    for entry in STORE.glob("*"):
        if entry.name != "files":
            shutil.rmtree(entry) if entry.is_dir() else entry.unlink()
    for entry in HOME.glob(".*"):
        if entry.name not in (".konan", ".android"):
            shutil.rmtree(entry) if entry.is_dir() else entry.unlink()


def settle():
    """Neither tool finds the files of the other in the page cache."""
    subprocess.run(["sudo", "sh", "-c", "sync; echo 3 > /proc/sys/vm/drop_caches"], check=True)


def ours():
    """Processes that this race started: they have its private home folder in their environment."""
    mark = f"HOME={HOME}".encode()
    found = []
    for folder in Path("/proc").glob("[0-9]*"):
        try:
            if mark in (folder / "environ").read_bytes().split(b"\0"):
                found.append(int(folder.name))
        except (OSError, ProcessLookupError):
            continue
    return found


def stop_all():
    """Daemons outlive the build, as on CI. They end before the next one starts, each by its own number."""
    for sign in (signal.SIGTERM, signal.SIGKILL):
        for pid in ours():
            try:
                os.kill(pid, sign)
            except ProcessLookupError:
                pass
        for _ in range(100):
            if not ours():
                return
            time.sleep(0.1)
    raise Failed("a daemon did not stop")


def available():
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith("MemAvailable:"):
            return int(line.split()[1]) // 1024


def cpu():
    """Seconds that all processors worked, without idle and waiting for disks."""
    fields = [int(x) for x in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]
    return (sum(fields) - fields[3] - fields[4]) / os.sysconf("SC_CLK_TCK")


def run(root, env, command, stage):
    result = subprocess.run([str(c) for c in command], cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode:
        if os.environ.get("APP") == KOTLINCONF or stage in ("SDK packages", "engine"):
            print((result.stdout[-1500:] + result.stderr[-2500:]).decode(errors="replace"), flush=True)
        else:
            print("Labels:", labels(result.stdout + result.stderr), flush=True)
        raise Failed(f"{stage} (exit={result.returncode})")
    return result.stdout


def labels(text):
    """What failed in HomeSafe, without a line of its log."""
    from homesafe import classify_message, classify_step
    found = Counter()
    try:
        report = json.loads(text[text.index(b"{"):text.rindex(b"}") + 1])
        for item in report.get("failed") or ():
            found["step " + classify_step(item["step"])] += 1
        for item in [*(report.get("errors") or ()), *(e for f in report.get("failed") or () for e in f.get("errors") or ())]:
            found[classify_message(item.get("message", ""))] += 1
    except (ValueError, KeyError, TypeError, AttributeError):
        for name in re.findall(rb"\b(?:[a-z]+\.)+([A-Z]\w+(?:Exception|Error))\b", text):
            found[name.decode()] += 1
        for name in re.findall(rb"Execution failed for task '(:[\w:]+)'", text):
            found[name.decode()] += 1
    return dict(found)


def measured(root, env, command, stage):
    before, low, done = available(), [available()], Event()

    def sample():
        while not done.wait(0.25):
            low[0] = min(low[0], available())
    watch = Thread(target=sample, daemon=True)
    watch.start()
    busy, start = cpu(), time.monotonic()
    try:
        output = run(root, env, command, stage)
        took = time.monotonic() - start
    finally:
        done.set()
        watch.join()
    return output, dict(seconds=round(took, 3), used_mib=before - low[0], cpu_seconds=round(cpu() - busy, 1))


# ---- the two builds

def environment(tool):
    env = {k: os.environ[k] for k in ("JAVA_HOME", "ANDROID_HOME", "RUNNER_OS", "RUNNER_TEMP", "GITHUB_ACTION") if k in os.environ}
    env.update(PATH=env["JAVA_HOME"] + "/bin:/usr/local/bin:/usr/bin:/bin", HOME=str(HOME), LANG="C.UTF-8",
               JAVA_TOOL_OPTIONS=f"-Duser.home={HOME}")
    app, case, *_ = config()
    if tool == "gradle":
        env["GRADLE_USER_HOME"] = str(gradle_home())
    else:
        # Tandoor also takes downloads from Gradle's cache if it finds one. Here it must bring its own.
        env.update(GRADLE_USER_HOME=str(NOTHING), TANDOOR_STORE=str(STORE), TANDOOR_CACHE="off",
                   TANDOOR_CMDLINE_TOOLS=LINT_SDK.split(";")[1])
        if case != "stability":
            env["TANDOOR_STRICT_IMPORT"] = "1"
    if (app, case) == (HOMESAFE, "bundle"):
        env.update(ANDROID_KEYSTORE_FILE=str(RACE / "key.p12"), ANDROID_KEYSTORE_PASSWORD="only-here",
                   ANDROID_KEY_ALIAS="race", ANDROID_KEY_PASSWORD="only-here")
    return env


def command(tool, offline, settings=None, engine="tandoor", profile=False):
    app, case, task, variant, _ = config()
    if tool == "gradle":
        return ["./gradlew", "--no-scan", "--no-build-cache", "--max-workers=4", *GRADLE[settings or CHOSEN[app, case]],
                *(["--offline"] if offline else []), *(["--profile"] if profile else []), task]
    return [Path(os.environ["RUNNER_TEMP"]) / "engine" / engine, "lint" if case == "lint" else "build", MODULE[app], "--variant", variant,
            *(["--bundle"] if case == "bundle" else []), "--once", "--locked", "--json", *(["--offline"] if offline else [])]


def fresh(tool):
    wipe(APP, RACE / "stability")
    APP.mkdir()
    subprocess.run(["tar", "-xf", RACE / f"{tool}.tar", "-C", APP], check=True)
    if tool == "tandoor":
        (RACE / "stability").mkdir()


def one(root):
    paths = list(root)
    if len(paths) != 1 or not paths[0].is_file():
        raise Failed("expected one output file")
    return paths[0]


def keep(tool, output):
    """Set aside what the check of the pair needs, and say what was built."""
    app, case, _, variant, small = config()
    module, folder = APP / FOLDER[app], OUT / tool
    wipe(folder)
    folder.mkdir(parents=True)
    report = json.loads(output) if tool == "tandoor" else {}
    if tool == "tandoor" and report.get("ok") is not True:
        raise Failed("Tandoor reported a failure")
    if case == "lint":
        found = lint_findings(app, tool, report)
        (folder / "lint").write_bytes(pickle.dumps(found))
        return dict(result=sha256(repr(sorted(found.items())).encode()).hexdigest()[:16], findings=sum(found.values()))
    if tool == "gradle":
        kind = "bundle" if case == "bundle" else "apk"
        made = one((module / "build/outputs" / kind / variant).glob("*.a[pa][kb]"))
        reports = module / "build/outputs/mapping" / variant
    else:
        made = APP / report["bundle" if case == "bundle" else "apk"]
        reports = made.parent
    shutil.copyfile(made, folder / "made.zip")
    if small:
        for name in ("mapping.txt", "configuration.txt", "seeds.txt", "r8/configuration.txt", "r8/seeds.txt"):
            if (reports / name).is_file():
                (folder / name).parent.mkdir(exist_ok=True)
                shutil.copyfile(reports / name, folder / name)
    if case == "stability":
        (folder / "stability").write_bytes(pickle.dumps(stability_reports(tool)))
    return dict(result=payload(folder / "made.zip"), mb=round(made.stat().st_size / 1e6, 1), **({"chosen": report["settings"]} if "settings" in report else {}))


def payload(path):
    """Everything in an APK or bundle but its signature, whose key can be made on the spot."""
    with ZipFile(path) as z:
        rows = sorted((i.filename, i.CRC, i.file_size, i.compress_type) for i in z.infolist()
                      if not re.fullmatch(r"META-INF/(MANIFEST\.MF|[^/]+\.(SF|RSA|DSA|EC))", i.filename))
    return sha256(repr(rows).encode()).hexdigest()[:16]


def stability_reports(tool):
    sys.path.insert(0, str(RACE / "source"))
    from scripts.ci import tandoor_stability as gate
    found = {}
    for module in gate.MODULES:
        path = (APP / module / "build/stability/compileAndroidMain" if tool == "gradle" else RACE / "stability" / module) / "stability-info.json"
        found[module] = sorted(gate.report(path.read_text(encoding="utf-8")))
    return found


def lint_findings(app, tool, report):
    module = APP / FOLDER[app]
    files = [module / "build/reports/lint-results-debug.xml"] if tool == "gradle" else \
        [APP / f for r in report["reports"] for f in r["files"] if f.endswith(".xml")]
    if not files:
        raise Failed("lint wrote no report")
    if app == HOMESAFE:
        from homesafe_lint import findings
        if tool == "tandoor" and len(files) != 17:
            raise Failed("expected 17 lint reports")
        return findings(APP, files)
    found = Counter()
    for file in files:
        for issue in ElementTree.parse(file).getroot().iter("issue"):
            location = issue.find("location")
            place = ("",) if location is None else ((module / location.get("file")).resolve().relative_to(APP).as_posix(), location.get("line"))
            found[issue.get("id"), issue.get("severity"), *place] += 1
    return found


def check(tool_env):
    """Whether both tools built the same. A difference in HomeSafe stops the race, except where it is known and listed."""
    app, case, _, variant, _ = config()
    env = dict(tool_env, ANDROID_HOME=str(RACE / "verify"))
    os.environ["ANDROID_HOME"], sdk = env["ANDROID_HOME"], os.environ["ANDROID_HOME"]
    left, right = (OUT / tool for tool in TOOLS)
    apks = [folder / "made.zip" for folder in (left, right)]
    notes = []
    try:
        if case == "lint":
            a, b = (pickle.loads((folder / "lint").read_bytes()) for folder in (left, right))
            if a != b:
                if app == HOMESAFE:
                    raise Failed(f"lint findings differ (only Gradle {sum((a - b).values())}, only Tandoor {sum((b - a).values())})")
                notes += [f"{n} × {issue} only from {name}" for name, rest in (("Gradle", a - b), ("Tandoor", b - a))
                          for issue, n in sorted(Counter(key[0] for key in rest.elements()).items())]
        elif app == HOMESAFE and case in ("debug", "stability"):
            from homesafe import Blocked, compare
            if case == "stability":
                a, b = (pickle.loads((folder / "stability").read_bytes()) for folder in (left, right))
                if a != b:
                    raise Failed(f"stability reports of {sum(a[m] != b[m] for m in a)} modules differ")
            try:
                compare(*apks, env)
            except Blocked as error:
                if case == "debug":
                    raise
                notes.append(str(error))
        elif app == HOMESAFE and case == "optimized":
            import homesafe_benchmark as driver
            constants = json.loads((RACE / "constants.json").read_text())
            driver.compare(*(driver.inspect(apk, folder, env, constants) for apk, folder in zip(apks, (left, right))))
        elif app == HOMESAFE:
            from homesafe_release import qualify
            qualify(*apks, expected_cert_sha256=(RACE / "certificate").read_text(), reference_r8=left, candidate_r8=right, env=env)
        elif case == "debug":
            from kotlinconf_android import compare
            compare(*apks)
        elif case == "bundle":
            from homesafe_release import diagnose_aabs
            missing = missing_components(*apks)
            notes += missing or [f["message"] for f in diagnose_aabs(*apks, reference_r8=left, candidate_r8=right, allow_unsigned=True)["findings"]]
        else:
            notes += optimized_differences(*apks, left, right)
    finally:
        os.environ["ANDROID_HOME"] = sdk
    return notes


def missing_components(gradle, tandoor):
    """A component of the manifest without its class would crash. Says which one, and whether the other tool has the entry or the class."""
    from homesafe_release import _parse_dex_bytes, parse_manifest_identity
    found = []
    for path in (gradle, tandoor):
        with ZipFile(path) as z:
            names = {n for group in parse_manifest_identity(z.read("base/manifest/AndroidManifest.xml"))["components"].values() for n in group}
            classes = {c for n in z.namelist() if re.fullmatch(r"base/dex/classes\d*\.dex", n) for c in _parse_dex_bytes(z.read(n), "race")["classes"]}
            found.append((names, classes))
    (g_names, g_classes), (t_names, t_classes) = found
    return [f"{name}: Gradle {'has' if name in g_names else 'lacks'} the manifest entry and {'has' if name in g_classes else 'lacks'} the class, "
            f"Tandoor {'has' if name in t_names else 'lacks'} the entry and {'has' if name in t_classes else 'lacks'} the class"
            for name in sorted((g_names - g_classes) | (t_names - t_classes))]


def optimized_differences(gradle, tandoor, left, right):
    from duckduckgo_release import resource_table, xml_tree
    from homesafe_release import parse_proguard_map_details
    notes = []
    if xml_tree(gradle, "AndroidManifest.xml") != xml_tree(tandoor, "AndroidManifest.xml"):
        notes.append("decoded manifests differ")
    if resource_table(gradle) != resource_table(tandoor):
        notes.append("decoded resource tables differ")
    with ZipFile(gradle) as a, ZipFile(tandoor) as b:
        names = [{n for n in z.namelist() if not re.fullmatch(r"classes\d*\.dex", n)} for z in (a, b)]
        for name, rest in (("Gradle", names[0] - names[1]), ("Tandoor", names[1] - names[0])):
            if rest:
                notes.append(f"{len(rest)} entries only in {name}'s APK, such as {sorted(rest)[0]}")
        changed = [n for n in sorted(names[0] & names[1]) if n not in ("AndroidManifest.xml", "resources.arsc") and a.read(n) != b.read(n)]
        if changed:
            notes.append(f"{len(changed)} other entries differ, such as {changed[0]}")
    a, b = (parse_proguard_map_details((folder / "mapping.txt").read_bytes(), "race") for folder in (left, right))
    if a["classes"] != b["classes"]:
        notes.append(f"R8 kept {len(a['classes'])} classes with Gradle and {len(b['classes'])} with Tandoor")
    return notes


# ---- before the race

def prepare():
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise Failed("this only runs on a hosted runner")
    app, case, *_ = config()
    RACE.mkdir()
    sdk = Path(os.environ["ANDROID_HOME"])
    (RACE / "sdk.json").write_text(json.dumps([str(p) for p in sdk_folders(sdk)]))
    for folder in (HOME, STORE, NOTHING, OUT):
        folder.mkdir()
    install_sdk([*SDK[app], LINT_SDK])
    shutil.copytree(sdk / "build-tools/36.0.0", RACE / "verify/build-tools/36.0.0")
    source, env = RACE / "source", environment("tandoor")
    shutil.copytree("source", source, symlinks=True)
    trees = {tool: RACE / ("tree-" + tool) for tool in TOOLS}
    for tool, tree in trees.items():
        tree.mkdir()
        if tool == "gradle" or app == HOMESAFE:
            archive = subprocess.Popen(["git", "archive", "HEAD"], cwd=source, stdout=subprocess.PIPE)
            subprocess.run(["tar", "-x", "-C", tree], stdin=archive.stdout, check=True)
            if archive.wait():
                raise Failed("git archive")
    if app == KOTLINCONF:
        prepare_kotlinconf(trees["tandoor"], source, env)
    elif case == "optimized":
        prepare_optimized(trees)
    elif case == "bundle":
        prepare_bundle(trees, env)
    elif case == "stability":
        prepare_stability(trees["tandoor"], env)
    for tool, tree in trees.items():
        subprocess.run(["tar", "-cf", RACE / f"{tool}.tar", "-C", tree, "."], check=True)
        shutil.rmtree(tree)
    stop_all()
    wipe(HOME, STORE)
    HOME.mkdir()
    print("Prepared", app, case, "on", os.cpu_count(), "processors with", available(), "MiB free")


def prepare_kotlinconf(tree, source, env):
    """The generated project that the tests of the CI actions use, with three lines closer to what Gradle does."""
    tree.rmdir()
    run(RACE, env, [sys.executable, "-B", HERE / "kotlinconf_migrate.py", source, tree], "KotlinConf project")
    for file, old, new in KOTLINCONF_LINES:
        file = tree / file
        text = file.read_text()
        if text.count(old) != 1:
            raise Failed("unexpected build file")
        file.write_text(text.replace(old, new))
    for variant in ("debug", "release"):
        run(tree, env, [Path(os.environ["RUNNER_TEMP"]) / "engine/tandoor", "lock", MODULE[KOTLINCONF], "--variant", variant], "lock")
    shutil.rmtree(tree / ".tandoor", ignore_errors=True)


def prepare_optimized(trees):
    import homesafe_benchmark as driver
    constants = [driver.prepare_locked(tree) for tree in trees.values()]
    if constants[0] != constants[1]:
        raise Failed("startup fixtures differ")
    (RACE / "constants.json").write_text(json.dumps(constants[0]))


def prepare_bundle(trees, env):
    """The release type asks for a key and for Firebase. Both are made up here and the same for both tools."""
    services = {"project_info": {"project_number": "1", "project_id": "race", "storage_bucket": "race.example"}, "configuration_version": "1",
                "client": [{"client_info": {"mobilesdk_app_id": "1:1:android:1", "android_client_info": {"package_name": "com.meticulouscreations.homesafe"}},
                            "oauth_client": [], "api_key": [{"current_key": "race"}],
                            "services": {"appinvite_service": {"other_platform_oauth_client": []}}}]}
    for tree in trees.values():
        (tree / "androidApp/google-services.json").write_text(json.dumps(services))
    key = ["-keystore", RACE / "key.p12", "-storepass", "only-here", "-alias", "race"]
    keytool = Path(env["JAVA_HOME"]) / "bin/keytool"
    run(RACE, env, [keytool, "-genkeypair", *key, "-storetype", "PKCS12", "-keyalg", "RSA", "-keysize", "2048", "-dname", "CN=Race"], "keytool")
    (RACE / "certificate").write_text(sha256(run(RACE, env, [keytool, "-exportcert", *key], "keytool")).hexdigest())


def prepare_stability(tree, env):
    """HomeSafe's own way to give Tandoor the analyzer that its Gradle build always applies, once, as if it were checked in."""
    sys.path.insert(0, str(RACE / "source"))
    from scripts.ci import tandoor_stability_native as native
    jars = RACE / "jars"
    jars.mkdir()
    # The lock names modules by their place in the project, and the reports go to one fixed folder.
    tree.rename(APP)
    native.overlay(APP, RACE / "stability", native.artifact(jars, "compose-stability-compiler"))
    run(APP, env, [Path(os.environ["RUNNER_TEMP"]) / "engine/tandoor", "lock", ":androidApp", "--variant", "debug"], "lock with the analyzer")
    shutil.rmtree(APP / ".tandoor", ignore_errors=True)
    APP.rename(tree)


# ---- kind "offline": how fast is the build itself

def build(tool, offline, settings=None, **options):
    env = environment(tool)
    output, stats = measured(APP, env, command(tool, offline, settings, **options), f"{tool} build")
    return output, stats


def clean(tool, settings=None, **options):
    fresh(tool)
    forget_derived()
    settle()
    output, stats = build(tool, True, settings, **options)
    return output, stats


def offline(tune=False):
    app, case, *_ = config()
    runner = int(os.environ["RUNNER_INDEX"])
    for tool in TOOLS[:1] if tune else TOOLS:
        fresh(tool)
        print("Downloading for", tool, flush=True)
        build(tool, False)
        stop_all()
    rows = []
    if tune:
        names = [n for n in os.environ.get("SETTINGS", "").split(";") if n] or list(GRADLE)
        if not set(names) <= set(GRADLE):
            raise Failed("no such settings")
        plan = [(i // len(names) + 1, "gradle", name) for i, name in enumerate(names + names[::-1])]
    else:
        plan = [(pair, tool, None) for pair, tool in schedule(PAIRS["offline"], runner)]
    seen, notes = {}, set()
    for i, (pair, tool, settings) in enumerate(plan):
        output, stats = clean(tool, settings)
        stop_all()
        made = keep(tool, output)
        if tool == "tandoor":
            stats["steps"] = [[s["step"], round(s["start"], 2), round(s["seconds"], 2)] for s in json.loads(output).get("steps", ())]
            if seen.setdefault("result", made["result"]) != made["result"]:
                raise Failed("two clean Tandoor builds differ")
        rows.append(dict(pair=pair, place=i + 1, tool=tool, settings=settings or (CHOSEN[app, case] if tool == "gradle" else ""), **stats, **made))
        print({k: v for k, v in rows[-1].items() if k != "steps"}, flush=True)
        if not tune and i % 2:
            notes.update(check(environment("tandoor")))
    result = dict(samples=rows, differences=sorted(notes))
    if not tune:
        result["profile"] = profile()
    write(result, "tune" if tune else "offline")


def profile():
    """One more clean build with each tool, not part of the race, that says where the time goes."""
    trace = RACE / "graph"
    trace.unlink(missing_ok=True)
    fresh("tandoor")
    forget_derived()
    settle()
    env = dict(environment("tandoor"), TANDOOR_RACE_GRAPH=str(trace))
    _, stats = measured(APP, env, command("tandoor", True, engine="probed"), "tandoor profile")
    stop_all()
    found = dict(tandoor=dict(stats, **analyse([json.loads(line) for line in trace.read_text().splitlines()], stats["seconds"])))
    _, stats = clean("gradle", profile=True)
    stop_all()
    tasks = Tasks()
    tasks.feed(one((APP / "build/reports/profile").glob("profile-*.html")).read_text())
    found["gradle"] = dict(stats, tasks=sorted(tasks.rows, key=lambda r: -r[1])[:14], sums=tasks.sums())
    return found


class Tasks(HTMLParser):
    """The rows of single tasks in Gradle's profile."""

    def __init__(self):
        super().__init__()
        self.rows, self.row, self.cell = [], [], None

    def handle_starttag(self, tag, attrs):
        if tag == "tr":
            self.row = []
        elif tag == "td":
            self.cell = ""

    def handle_data(self, data):
        if self.cell is not None:
            self.cell += data

    def handle_endtag(self, tag):
        if tag == "td" and self.cell is not None:
            self.row.append(self.cell.strip())
            self.cell = None
        elif tag == "tr" and len(self.row) == 3 and self.row[2] != "(total)" and self.row[0].startswith(":"):
            match = re.fullmatch(r"(?:(\d+)m\s*)?(\d+(?:[.,]\d+)?)s", self.row[1])
            if match:
                self.rows.append([self.row[0], 60 * int(match[1] or 0) + float(match[2].replace(",", "."))])

    def sums(self):
        found = Counter()
        for name, seconds in self.rows:
            task = name.rsplit(":", 1)[-1].lower()
            kind = next((kind for part, kind in (("r8", "R8"), ("ksp", "Kotlin"), ("kotlin", "Kotlin"), ("compileandroidmain", "Kotlin"), ("javac", "javac"),
                                                 ("lint", "lint"), ("dex", "D8")) if part in task), "other tasks")
            found[kind] += seconds
        return {k: round(v, 1) for k, v in found.most_common()}


def kind_of(step):
    return KINDS.get(step.partition(" ")[2] or step, "Tandoor")


def analyse(rows, wall):
    """The longest chain of steps that wait for each other, and what its time was spent on. All graphs of a command follow each other."""
    graphs = defaultdict(dict)
    for graph, step, start, took, after, name in rows:
        graphs[graph][step] = (start, took, after, name)
    path = []
    for graph in sorted(graphs):
        steps, best = graphs[graph], {}
        # A step starts after all that it waits for, so the start gives an order.
        for step in sorted(steps, key=lambda s: (steps[s][0], s)):
            _, took, after, _ = steps[step]
            before = max((a for a in after if a in best), key=lambda a: best[a][0], default=None)
            best[step] = (took + (best[before][0] if before is not None else 0), before)
        step, chain = max(best, key=lambda s: best[s][0], default=None), []
        while step is not None:
            chain.append(step)
            step = best[step][1]
        path += [[steps[s][3], round(steps[s][1], 2)] for s in reversed(chain)]
    # Lint, for one, is no step. It can run before the graph, between two of them or after.
    busy = end = 0
    for start, took in sorted((r[2], r[3]) for r in rows):
        busy, end = busy + max(0, start + took - max(end, start)), max(end, start + took)
    sums, on_path = Counter(), Counter()
    for _, _, _, took, _, name in rows:
        sums[kind_of(name)] += took
    for name, took in path:
        on_path[kind_of(name)] += took
    return dict(slowest=sorted(([r[5], round(r[3], 2)] for r in rows), key=lambda r: -r[1])[:14], path=path, graph_seconds=round(busy, 2),
                path_seconds=round(sum(on_path.values()), 2), outside_seconds=round(wall - busy, 2),
                on_path={k: round(v, 1) for k, v in on_path.most_common()}, sums={k: round(v, 1) for k, v in sums.most_common()})


PROBE = """
    if let Some(path) = std::env::var_os("TANDOOR_RACE_GRAPH") {
        use std::io::Write;
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let offset = t0.duration_since(*START.get_or_init(|| t0));
        let mut out = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        for r in &s.ran {
            writeln!(out, "[{},{},{},{},{:?},{:?}]", offset.as_micros(), r.step, (offset + r.start).as_secs_f64(), r.took.as_secs_f64(), steps[r.step].after, steps[r.step].name).unwrap();
        }
    }
"""


def probe(engine):
    path = Path(engine) / "engine/crates/tandoor/src/sched.rs"
    marker, text = "let s = state.into_inner().unwrap();", path.read_text()
    if text.count(marker) != 1:
        raise Failed("the scheduler of this engine has another form")
    path.write_text(text.replace(marker, marker + PROBE))


# ---- kind "versus": two engines in turn, whose results must be the same

def versus():
    runner = int(os.environ["RUNNER_INDEX"])
    fresh("tandoor")
    build("tandoor", False)
    stop_all()
    rows, seen = [], None
    engines = ("before", "tandoor")
    for pair in range(int(os.environ.get("PAIRS") or 3)):
        for engine in engines if (pair + runner) % 2 == 0 else engines[::-1]:
            output, stats = clean("tandoor", engine=engine)
            stop_all()
            made = keep("tandoor", output)
            report, classes = json.loads(output), sha256()
            for file in sorted(p for p in (APP / ".tandoor").rglob("*") if p.is_file() and {"kotlin", "javac"} & set(p.relative_to(APP).parts) and "early" not in p.parts):
                classes.update(str(file.relative_to(APP)).encode() + sha256(file.read_bytes()).digest())
            made["classes"] = classes.hexdigest()[:16]
            made["warnings"] = sha256(json.dumps(report.get("warnings"), sort_keys=True).encode()).hexdigest()[:16]
            if seen is None:
                seen = made
            different = sorted(k for k in made if made[k] != seen[k])
            steps = [[s["step"], round(s["start"], 1), round(s["seconds"], 1)] for s in json.loads(output).get("steps", ())]
            print("result", dict(pair=pair + 1, engine=engine, **stats, different=different), flush=True)
            if pair < 2:
                print("steps", engine, "; ".join(f"{a}@{b}+{c}" for a, b, c in steps if c >= 1 and (kind_of(a) == "Kotlin" or a.startswith(":") or c > 5)), flush=True)
            rows.append(dict(pair=pair + 1, engine=engine, **stats, different=different))
    for key in ("seconds", "cpu_seconds", "used_mib"):
        by = {e: [r[key] for r in rows if r["engine"] == e] for e in engines}
        changes = [round(100 * (n / o - 1), 1) for o, n in zip(by["before"], by["tandoor"])]
        print("summary", key, {e: median(v) for e, v in by.items()}, "changes %", changes, "median", median(changes), flush=True)
    write(dict(samples=[], differences=[]), "offline")
    if any(r["different"] for r in rows):
        raise Failed("the engines gave different results")


# ---- kind "kotlin": where the time of the compilers goes

def threads(found, done):
    """Processor seconds by name of thread, of the compiler process. A thread that ended keeps its last value."""
    tick = os.sysconf("SC_CLK_TCK")
    while not done.wait(0.5):
        for pid in ours():
            try:
                if Path(f"/proc/{pid}/comm").read_text().strip() != "java":
                    continue
                for task in Path(f"/proc/{pid}/task").iterdir():
                    text = (task / "stat").read_text()
                    fields = text[text.rindex(")") + 2:].split()
                    found[pid, task.name] = (text[text.index("(") + 1:text.rindex(")")], (int(fields[11]) + int(fields[12])) / tick)
            except (OSError, ValueError):
                continue


def kotlin():
    app, case, *_ = config()
    fresh("tandoor")
    build("tandoor", False)
    stop_all()
    options = os.environ.get("SETTINGS") or "plain;recorded;alone"
    result = {}
    for kind in options.split(";"):
        folder, trace = RACE / "kprofile", RACE / "graph"
        wipe(folder)
        folder.mkdir()
        trace.unlink(missing_ok=True)
        fresh("tandoor")
        forget_derived()
        settle()
        java = [f"-Dtandoor.kprofile={folder}"]
        if kind == "recorded":
            java.append("-XX:FlightRecorderOptions=stackdepth=1024")
            java.append(f"-XX:StartFlightRecording=filename={folder}/run.jfr,settings=profile,dumponexit=true,maxsize=2g")
        if kind == "alone":
            java.append("-Dtandoor.kheader=1")
        env = dict(environment("tandoor"), TANDOOR_JAVA_OPTIONS=" ".join(java), TANDOOR_RACE_GRAPH=str(trace))
        if kind == "alone":
            env["TANDOOR_THREADS"] = "1"
        found, done = {}, Event()
        watch = Thread(target=threads, args=(found, done), daemon=True)
        watch.start()
        _, stats = measured(APP, env, command("tandoor", True, engine="probed"), "kotlin profile")
        done.set()
        watch.join()
        stop_all()
        sums = Counter()
        for name, seconds in found.values():
            sums[re.sub(r"[#\d]+$", "", name).strip()] += seconds
        rows = [json.loads(line) for line in trace.read_text().splitlines()]
        print(f"== {kind}", stats, flush=True)
        print("threads", {k: round(v, 1) for k, v in sums.most_common(12)}, flush=True)
        for r in sorted((r for r in rows if kind_of(r[5]) == "Kotlin" and r[3] > 0.2), key=lambda r: r[2]):
            print(f"step {r[5]} start={r[2]:.1f} took={r[3]:.1f}")
        for file in sorted(folder.glob("*.txt")):
            print("module", file.name[:-4], file.read_text())
            try:
                perf = json.loads(file.with_suffix(".json").read_text())
            except (OSError, ValueError) as error:
                print("  no phases", type(error).__name__, [f.name for f in folder.glob(file.name[:-4] + "*")])
                continue
            perf = perf[0] if isinstance(perf, list) else perf
            print("  ", {k: v for k, v in perf.items() if isinstance(v, (int, float, dict)) or k == "gcStats"}, flush=True)
        if kind == "recorded":
            subprocess.run([Path(env["JAVA_HOME"]) / "bin/java", "-Xmx4g", HERE / "JfrSummary.java", folder / "run.jfr"], check=True)
        result[kind] = stats
    write(dict(samples=[], differences=[]), "offline")


# ---- kind "job": how long is a fresh CI job

def begin(tool, pair, cache):
    """The machine as GitHub hands it over, but for the checkout and the JDK, which are the same for both."""
    stop_all()
    fresh(tool)
    wipe(HOME, STORE, gradle_home(), NOTHING, RACE / "tool")
    reset_sdk()
    HOME.mkdir()
    NOTHING.mkdir()
    settle()
    with open(os.environ["GITHUB_ENV"], "a") as out:
        # The action restores once in a job. Here every build is a job.
        out.write("GRADLE_BUILD_ACTION_SETUP_COMPLETED=\n")
    (RACE / "begin.json").write_text(json.dumps([tool, pair, cache, time.time()]))


def from_libraries(tool, home, store):
    """What a cache of this tool is for, by folder. A build that adds to it did not find it there."""
    if tool == "gradle":
        return {"files": {p.name for p in (home / "caches/modules-2/files-2.1").glob("*/*/*/*")}}
    return {folder: {p.name for p in (store / folder).glob("*")} for folder in ("files", "dex")}


def finish(tool, pair, cache):
    app, case, *_ = config()
    *same, start = json.loads((RACE / "begin.json").read_text())
    if same != [tool, pair, cache]:
        raise Failed("the steps of the workflow are out of order")
    marks = [("restore", time.time() - start)]

    def mark(name):
        marks.append((name, time.time() - start - sum(t for _, t in marks)))
    downloads = gradle_home() / "caches/modules-2" if tool == "gradle" else STORE / "files"
    if downloads.is_dir() != (cache == "usual"):
        raise Failed("the cache was not in the state that this build is for")
    install_sdk([*SDK[app], *([LINT_SDK] if tool == "tandoor" and lints(app, case) else [])])
    mark("sdk")
    if tool == "tandoor":
        # The published engine nearest to the one in the race: its download and its checks take as long.
        commit, digest = (HERE / "ci_actions.pin").read_text().strip().split(":")
        run(HERE, dict(os.environ), [sys.executable, HERE.parent / "install_prebuilt.py", commit, "--sha256", digest, "--to", RACE / "tool/tandoor"], "engine")
        mark("engine")
    paused = time.time()
    kept = from_libraries(tool, gradle_home(), STORE)
    start += time.time() - paused
    output, stats = build(tool, False)
    mark("build")
    total = time.time() - start
    stop_all()
    now = from_libraries(tool, gradle_home(), STORE)
    stats["cached"] = {folder: dict(restored=len(kept[folder]), new=len(now[folder] - kept[folder])) for folder in now}
    if (tool, cache) == ("tandoor", "usual") and any(n["new"] for n in stats["cached"].values()):
        raise Failed(f"the cache lacked something: {stats['cached']}")
    made = keep(tool, output)
    stats.update(seconds=round(total, 3), parts={k: round(v, 1) for k, v in marks})
    file = RACE / "rows.json"
    rows = json.loads(file.read_text()) if file.exists() else dict(samples=[], differences=[])
    rows["samples"].append(dict(pair=int(pair), place=len(rows["samples"]) + 1, tool=tool, cache=cache,
                                settings=CHOSEN[app, case] if tool == "gradle" else "", **stats, **made))
    print(rows["samples"][-1], flush=True)
    if len({r["result"] for r in rows["samples"] if r["tool"] == "tandoor"}) > 1:
        raise Failed("two clean Tandoor builds differ")
    if len(rows["samples"]) % 2 == 0:
        rows["differences"] = sorted({*rows["differences"], *check(environment("tandoor"))})
    file.write_text(json.dumps(rows))
    write(rows, "job")


def gather(store, kept):
    """Adds what the store has from libraries. The same name is the same content, whatever case it is from."""
    for folder in LIBRARIES:
        for entry in (store / folder).glob("*"):
            to = kept / folder / entry.name
            if not to.exists():
                to.parent.mkdir(parents=True, exist_ok=True)
                entry.rename(to)


def seed():
    """Both caches as the default branch would leave them after all cases of one app. Gradle's holds downloads and what it derives
    from libraries, so Tandoor's does too. Neither has anything made from the app's own modules."""
    kept = Path("/home/runner/seed-store")
    for case in os.environ["CASES"].split(","):
        os.environ["CASE"] = case
        prepare()
        for tool in TOOLS:
            fresh(tool)
            print("Filling the cache of", tool, "with", case, flush=True)
            build(tool, False)
            stop_all()
        gather(STORE, kept)
        print("Left out:", *sorted(p.name for p in STORE.iterdir() if p.name not in LIBRARIES))
        wipe(RACE)
    RACE.mkdir()
    kept.rename(STORE)
    for folder in (gradle_home(), *(STORE / n for n in LIBRARIES)):
        print(folder.name, "has", sum(p.stat().st_size for p in folder.rglob("*") if p.is_file() and not p.is_symlink()) // 2**20, "MiB", flush=True)


# ---- results

def write(result, kind):
    app, case, *_ = config()
    metrics = dict(app=app, case=case, kind=kind, runner=int(os.environ["RUNNER_INDEX"]), engine=os.environ["ENGINE_COMMIT"], harness=os.environ["GITHUB_SHA"],
                   run=os.environ["GITHUB_RUN_ID"], cpu=cpu_model(), cpu_count=os.cpu_count(), memory_mib=memory_total(), image=os.getenv("ImageVersion"), **result)
    Path("metrics.json").write_text(json.dumps(metrics, indent=1))


def cpu_model():
    return next((line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines() if line.startswith("model name")), "")


def memory_total():
    return int(Path("/proc/meminfo").read_text().split()[1]) // 1024


def paired(samples):
    """The change of each pair: Tandoor against the Gradle build next to it."""
    pairs = defaultdict(dict)
    for row in samples:
        pairs[row["runner"], row["pair"]][row["tool"]] = row
    return {key: pair for key, pair in sorted(pairs.items()) if len(pair) == 2}


def change(pair, key="seconds"):
    return 100 * (pair["tandoor"][key] / pair["gradle"][key] - 1)


def spread(values):
    return f"{min(values):.0f}–{max(values):.0f}"


def group(metrics):
    """Samples by app, case and kind of clean, of all runners."""
    found = defaultdict(list)
    for m in metrics:
        for row in m["samples"]:
            found[m["app"], m["case"], "offline" if m["kind"] == "offline" else row["cache"]].append(dict(row, runner=m["runner"]))
    return found


KIND_TITLES = {"offline": "Downloads present, nothing else: pure build speed",
               "none": "A fresh CI job without a cache", "usual": "A fresh CI job with a cache of downloads and converted libraries"}


def summary(metrics):
    lines = []
    groups = group(m for m in metrics if m["kind"] in ("offline", "job"))
    for kind, title in KIND_TITLES.items():
        rows = [(key, paired(samples)) for key, samples in sorted(groups.items()) if key[2] == kind]
        if not rows:
            continue
        lines += [f"### {title}", "", "|App|Case|Pairs|Gradle s|Tandoor s|Median change|Changes|Gradle memory|Tandoor memory|", "|---|---|---:|---:|---:|---:|---:|---:|---:|"]
        for (app, case, _), pairs in rows:
            g, t = ([p[tool]["seconds"] for p in pairs.values()] for tool in TOOLS)
            changes = [change(p) for p in pairs.values()]
            memory = [max(p[tool]["used_mib"] for p in pairs.values()) for tool in TOOLS]
            lines.append(f"|{app}|{case}|{len(pairs)}|{median(g):.1f} ({spread(g)})|{median(t):.1f} ({spread(t)})|{median(changes):+.1f}%"
                         f"|{min(changes):+.1f} to {max(changes):+.1f}%|{memory[0]}|{memory[1]}|")
        lines.append("")
    return lines


def details(metrics):
    lines = []
    groups = group(m for m in metrics if m["kind"] in ("offline", "job"))
    for (app, case, kind), samples in sorted(groups.items()):
        lines += [f"#### {app} {case}, {KIND_TITLES[kind].lower()}", "", "|Runner|Pair|First|Gradle s|Tandoor s|Change|Memory MiB|CPU s|" + ("Gradle parts|Tandoor parts|" if kind != "offline" else ""),
                  "|---:|---:|---|---:|---:|---:|---:|---:|" + ("---|---|" if kind != "offline" else "")]
        for (runner, pair), p in paired(samples).items():
            g, t = p["gradle"], p["tandoor"]
            parts = "".join(", ".join(f"{k} {v:.0f}" for k, v in row["parts"].items()) + "|" for row in (g, t)) if kind != "offline" else ""
            lines.append(f"|{runner}|{pair}|{'gradle' if g['place'] < t['place'] else 'tandoor'}|{g['seconds']:.1f}|{t['seconds']:.1f}|{change(p):+.1f}%"
                         f"|{g['used_mib']} / {t['used_mib']}|{g['cpu_seconds']:.0f} / {t['cpu_seconds']:.0f}|{parts}")
        lines.append("")
    for m in metrics:
        if m.get("differences"):
            lines += [f"{m['app']} {m['case']}, {m['kind']}, runner {m['runner']}, differences between the outputs: {'; '.join(m['differences'])}", ""]
    return lines


def profiles(metrics):
    lines = []
    for m in metrics:
        if "profile" not in m:
            continue
        t, g = m["profile"]["tandoor"], m["profile"]["gradle"]
        text = lambda d: ", ".join(f"{k} {v:.1f}" for k, v in d.items())
        steps = lambda rows: ", ".join(f"{n} {s:.1f}" for n, s in rows)
        lines += [f"#### {m['app']} {m['case']}, runner {m['runner']}, one more build of each", "",
                  f"- Tandoor {t['seconds']:.1f} s, of which {t['graph_seconds']:.1f} s with a step at work and {t['outside_seconds']:.1f} s without one. The longest chain takes {t['path_seconds']:.1f} s: {text(t['on_path'])}",
                  f"- Chain: {steps(r for r in t['path'] if r[1] >= 0.3)}", f"- Slowest steps: {steps(t['slowest'])}", f"- Sum over all steps: {text(t['sums'])}",
                  f"- Gradle {g['seconds']:.1f} s. Slowest tasks: {steps(g['tasks'])}", f"- Sum over all tasks: {text(g['sums'])}", ""]
    return lines


def tuning(metrics):
    lines = []
    for m in metrics:
        if m["kind"] != "tune":
            continue
        lines += [f"#### Gradle settings, {m['app']} {m['case']}, runner {m['runner']}", "", "|Settings|Seconds|Memory MiB|", "|---|---:|---:|"]
        for name in dict.fromkeys(r["settings"] for r in m["samples"]):
            rows = [r for r in m["samples"] if r["settings"] == name]
            lines.append(f"|{name}|{' / '.join(str(r['seconds']) for r in rows)}|{max(r['used_mib'] for r in rows)}|")
        lines.append("")
    return lines


def report(folder):
    metrics = sorted((json.loads(p.read_text()) for p in Path(folder).rglob("metrics.json")), key=lambda m: (m["app"], m["case"], m["kind"], m["runner"]))
    head = [f"Engine {', '.join(sorted({m['engine'] for m in metrics}))}. Runners: {', '.join(sorted({m['cpu'] for m in metrics}))}.", ""]
    print("\n".join(head + tuning(metrics) + summary(metrics) + profiles(metrics) + details(metrics)))


def own_caches(rows, started, run, on_main, filled):
    """What this run saved. The names of setup-gradle's entries do not say whose they are, but they are from before `filled`, when the
    jobs that save ended. On the default branch other workflows save such entries too, so there they stay."""
    found = []
    for id, key, created, size in rows:
        sure = key.startswith("clean-race-") and key.endswith("-" + run)
        if created >= started and (sure or not on_main and key.startswith("gradle-") and created <= filled):
            print(key, int(size) // 10**6, "MB", file=sys.stderr)
            found.append(id)
    return found


def plan():
    apps, cases, kind, runners = (os.environ[k] for k in ("APPS", "CASES", "KIND", "RUNNERS"))
    jobs = [dict(app=app, case=case, kind=k, runner=i) for i in range(int(runners)) for app in CASES if apps in ("all", app)
            for case in CASES[app] if cases == "all" or case in cases.split(",") for k in ("offline", "job", "tune", "kotlin", "versus") if kind == k or (kind == "both" and k in ("offline", "job"))]
    if not jobs:
        raise Failed("no such case")
    return jobs


def main(args):
    if args[0] == "plan":
        jobs = plan()
        print("race=" + json.dumps([j for j in jobs if j["kind"] != "job"]))
        print("job=" + json.dumps([dict(j, first=order(j["runner"])[0], second=order(j["runner"])[1]) for j in jobs if j["kind"] == "job"]))
        print("seed=" + json.dumps([dict(app=app, cases=",".join(sorted({j["case"] for j in jobs if j["app"] == app and j["kind"] == "job"})))
                                    for app in sorted({j["app"] for j in jobs if j["kind"] == "job"})]))
    elif args[0] == "probe":
        probe(args[1])
    elif args[0] == "caches":
        rows = [line.split("\t") for line in Path(args[1]).read_text().splitlines()]
        print("\n".join(own_caches(rows, args[2], os.environ["GITHUB_RUN_ID"], args[3] != "branch", args[4])))
    elif args[0] == "report":
        report(args[1])
    elif os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise Failed("this only runs on a hosted runner")
    else:
        {"prepare": prepare, "offline": offline, "kotlin": kotlin, "versus": versus, "tune": lambda: offline(tune=True), "seed": seed, "begin": begin, "finish": finish}[args[0]](*args[1:])


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except Exception as error:
        from homesafe import Blocked
        frame = error.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        known = isinstance(error, (Failed, Blocked)) or os.environ.get("APP") == KOTLINCONF
        sys.exit(f"Clean race failed: {type(error).__name__} {error if known else ''} ({Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno})")
