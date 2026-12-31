"""Two fresh CI playDebug pairs on one hosted machine.

Use engine-ci-apps.yml with fresh_duckduckgo set to the Gradle setting
chosen in ddg-clean.json. Both tools get their own fresh home for every
build and the same disposable signing identity. Only the one-time strict
migration may use the main-branch download caches.

As in the clean race, checkout and JDK setup are common inputs. The clock
runs from SDK setup through the online signed build, including deployment
of the verified release on each Tandoor turn. Show verification and staging
separately. Compare both signed outputs with an independent offline rebuild.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

from build_key import keystore
import ci_apps as ci
import duckduckgo_build as ddg
import duckduckgo_clean as cold
from duckduckgo_profile import apk_layout, require_same_apk

HERE = Path(__file__).resolve().parent
# The released engine imports and builds. Never substitute a locally compiled binary.
ENGINE = "514e75da176bcbacba321fca89e227b8b9b2eb70"
DIGEST = "d50c17e8b154a599151d88d10ae475a043ef6600a377d9290b6d9a8128bcbe8c"
PACKAGES = ("platforms;android-36", "build-tools;36.0.0", "cmake;3.22.1",
            "ndk;30.0.16248370", "ndk;28.2.13676358")


def sdk_packages(sdk):
    return {path.relative_to(sdk) for kind in ("platforms", "build-tools", "cmdline-tools",
                                             "ndk", "cmake", "sources")
            for path in (sdk / kind).glob("*")}


def reset_sdk(sdk, baseline):
    # As in the clean race, restore the image's package inventory between jobs.
    # Never remove a package outside the set requested by this fixture.
    extra = sdk_packages(sdk) - baseline
    if extra - {Path(*p.split(";")) for p in PACKAGES}:
        raise ValueError(f"Unexpected SDK installation during build: {extra}")
    for path in extra:
        shutil.rmtree(sdk / path)
    if sdk_packages(sdk) != baseline:
        raise ValueError("SDK image changed")


def install_sdk(env):
    subprocess.run([sys.executable, HERE / "install_sdk.py", *PACKAGES], check=True, env=env)


def install_engine(binary, env, token):
    if binary.exists():
        raise ValueError("Engine already installed")
    subprocess.run([sys.executable, HERE.parent / "install_prebuilt.py", ENGINE,
                    "--sha256", DIGEST, "--to", binary], env=dict(env, GH_TOKEN=token), check=True)
    if ci.sha(binary) != DIGEST:
        raise ValueError("Wrong engine after installation")


def environment(state, *, create=True):
    # No inherited caches, alternate output roots, setup credentials or Java options.
    home = state / "home"
    if create:
        state.mkdir()
        home.mkdir()
    java = os.environ["JAVA_HOME"]
    return dict(HOME=str(home), ANDROID_USER_HOME=str(home / ".android"),
                JAVA_HOME=java, JAVA_TOOL_OPTIONS=f"-Duser.home={home}",
                PATH=f"{java}/bin:/usr/local/bin:/usr/bin:/bin", LANG="C.UTF-8",
                ANDROID_HOME=os.environ["ANDROID_HOME"], CI="true", GITHUB_ACTIONS="true",
                GRADLE_USER_HOME=str(state / "gradle"), GRADLE_OPTS="-Dorg.gradle.workers.max=4",
                ORG_GRADLE_PROJECT_useProprietaryFont="false", CMAKE_BUILD_PARALLEL_LEVEL="4",
                TANDOOR_STORE=str(state / "store"), TANDOOR_STRICT_IMPORT="1",
                TANDOOR_CACHE="off", TANDOOR_HEAP="6g", TANDOOR_THREADS="4")


def downloads(tool, state):
    if tool == "gradle":
        files = (state / "gradle/caches/modules-2").glob("files-*/*/*/*/*/*")
    else:
        if (state / "gradle/caches").exists():
            raise ValueError("Tandoor used Gradle's cache")
        files = (state / "store/files").glob("*/*")
    sizes = [p.stat().st_size for p in files if p.is_file()]
    if not sizes:
        raise ValueError(f"No {tool} dependency downloads")
    return dict(files=len(sizes), bytes=sum(sizes))


def fingerprint(row, apk):
    return dict(label=f"{row['phase']} {row['pair']}", sha256=row["sha256"],
                _steps=[s[0] for s in row["steps"]], _layout=apk_layout(apk))


def settle():
    # A Gradle stop request can finish before the importer or its compiler exits.
    deadline = time.monotonic() + 90
    while True:
        names = subprocess.check_output(["ps", "-eo", "comm="], text=True).splitlines()
        if not {"java", "tandoor", "aapt2", "kotlinc"}.intersection(map(str.strip, names)):
            return
        if time.monotonic() >= deadline:
            raise RuntimeError("Previous build worker still running")
        time.sleep(0.25)


def inventory(tool, state, *, after=False):
    from clean_race import LIBRARIES, from_libraries
    gradle, store = state / "gradle", state / "store"
    if tool == "tandoor":
        if gradle.exists() or not store.is_dir() or (not after and any(p.name not in LIBRARIES for p in store.iterdir())):
            raise ValueError("Unexpected Tandoor cache inputs")
    elif store.exists() or (not after and any((gradle / "caches").glob("build-cache-*"))):
        raise ValueError("Unexpected Gradle cache inputs")
    kept = from_libraries(tool, gradle, store)
    if not all(kept.values()):
        raise ValueError("Missing dependency cache")
    return kept


def begin(root, template, tool, baseline):
    state, project = root / tool, root / "checkout"
    env = environment(state)
    shutil.copytree(template, project, symlinks=True)
    settle()
    reset_sdk(Path(env["ANDROID_HOME"]), baseline)
    subprocess.run(["sudo", "sh", "-c", "sync; echo 3 > /proc/sys/vm/drop_caches"], check=True)
    return time.monotonic()


def sample(root, template, tool, pair, setting, baseline, token, *, restore_start=None):
    state, project = root / tool, root / "checkout"
    binary = state / "bin/tandoor"
    args = cold.command(tool, setting, offline=False)
    if tool == "tandoor":
        args[0] = str(binary)
    cached = restore_start is not None
    print("Fresh job", "dependencies" if cached else "no cache", pair, args, flush=True)
    start = restore_start if cached else begin(root, template, tool, baseline)
    env = environment(state, create=False)
    if cached:
        if any((state / name).exists() for name in ("gradle", "store")):
            raise ValueError("Unexpected dependency state before restore")
        (root / "cache" / tool).rename(state / ("gradle" if tool == "gradle" else "store"))
        kept = inventory(tool, state)
    restored = time.monotonic() if cached else start
    key = Path(env["ANDROID_USER_HOME"]) / "debug.keystore"
    key.parent.mkdir()
    shutil.copyfile(root / "debug.keystore", key)
    install_sdk(env)
    ready = time.monotonic()
    if tool == "tandoor":
        install_engine(binary, env, token)
    installed = time.monotonic() if tool == "tandoor" else ready
    if not cached and any((state / name).exists() for name in ("gradle", "store")):
        raise ValueError("Dependency state exists before build")
    stdout, stats = cold.build(project, env, args)
    built = time.monotonic()
    apk, details = cold.output(project, tool, stdout, state / "store",
                               restored_dex=kept.get("dex") if cached else None)
    identity = ci.verify(apk, cold.APP, "")
    staged = root / (tool + ".apk")
    shutil.copyfile(apk, staged)
    digest = ci.sha(staged)
    end = time.monotonic()
    row = dict(phase="measure", tool=tool, pair=pair, command=args, identity=identity, sha256=digest,
               seconds=built-start, restore=restored-start, sdk=ready-restored, engine=installed-ready, verify_stage=end-built,
               staged_seconds=end-start, downloads=downloads(tool, state), **stats, **details)
    if cached:
        now = inventory(tool, state, after=True)
        row["cached"] = {k: dict(restored=len(v), new=len(now[k] - v)) for k, v in kept.items()}
        if tool == "tandoor" and now != kept:
            raise ValueError("Tandoor dependency cache was incomplete")
    print(json.dumps({k: v for k, v in row.items() if k != "steps"}), flush=True)
    ddg.verify_apk(staged, {})
    if tool == "tandoor" and ci.sha(project / "tandoor.lock") != ci.sha(template / "tandoor.lock"):
        raise ValueError("Changed the migrated lock")
    shutil.rmtree(project)
    return row, env


def replay(root, template, env):
    # Same debug identity and executable, new checkout, no Gradle files or derived store entries.
    state = root / "tandoor"
    store = state / "reference"
    store.mkdir()
    (store / "files").symlink_to(state / "store/files", target_is_directory=True)
    env = dict(env, TANDOOR_STORE=str(store), PATH=str(state / "bin") + os.pathsep + env["PATH"])
    return cold.sample(root, template, "tandoor", "reference", 0, None, env)


def pairs(root, templates, result, baseline, token, seed=None):
    runs = result["runs"]
    reference = None
    for pair, order in enumerate(cold.PAIRS, 1):
        for tool in order:
            row, env = sample(root, templates[tool], tool, pair, result["setting"], baseline, token)
            runs.append(row)
            if tool == "tandoor":
                staged = root / "tandoor.apk"
                actual = fingerprint(row, staged)
                if reference is None:
                    clean = result["reference"] = replay(root, templates[tool], env)
                    reference = fingerprint(clean, staged)
                require_same_apk(reference, actual)
            if seed and pair == len(cold.PAIRS):
                seed(root, tool)
            shutil.rmtree(root / tool)
        if runs[-1]["identity"] != runs[-2]["identity"]:
            raise ValueError("APK identities differ")
        result["comparisons"].append(ci.compare("duckduckgo", root / "gradle.apk", root / "tandoor.apk"))
    cold.summarize(result, result["reference"], ("seconds", "build", "staged_seconds"))


def benchmark(root, source, report, setting, token, seed=None):
    if setting not in cold.SETTINGS:
        raise ValueError("Select the winning Gradle settings from the cold run")
    sdk = Path(os.environ["ANDROID_HOME"])
    baseline = sdk_packages(sdk)
    result = dict(revision=cold.APP.revision, variant=cold.APP.variant, setting=setting,
                  harness=os.environ["GITHUB_SHA"], tandoor_commit=ENGINE, tandoor_sha256=DIGEST,
                  image=os.getenv("ImageVersion"), java=os.environ["JAVA_HOME"],
                  sdk_packages=PACKAGES, image_packages=sorted(map(str, baseline)), runs=[], comparisons=[])
    try:
        # The app has already migrated before CI. Only this preparation can see the import caches.
        start = time.monotonic()
        original = root / "original"
        ddg.checkout(source, original)
        keystore(root / "debug.keystore")
        install_sdk(os.environ)
        install_engine(root / "prepare/tandoor", os.environ, token)
        path = os.environ["PATH"]
        os.environ["PATH"] = str(root / "prepare") + os.pathsep + path
        try:
            migrated = ci.prepare("duckduckgo", source, root, report.parent, original)
        finally:
            os.environ["PATH"] = path
        result["lock_sha256"] = ci.sha(migrated / "tandoor.lock")
        result["preparation_seconds"] = time.monotonic() - start
        pairs(root, {"gradle": original, "tandoor": migrated}, result, baseline, token, seed)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            print("### DuckDuckGo playDebug · two fresh CI pairs · no caches\n", file=summary)
            print(f"Gradle {setting}, Tandoor {ENGINE[:9]}. Common checkout, JDK and one-time migration excluded.\n", file=summary)
            for name, label in [("seconds", "SDK, engine deployment and build"), ("build", "Build with downloads"),
                                ("staged_seconds", "Including verification and staging")]:
                stats = result[name]
                print(f"* {label} — Gradle {stats['median_seconds']['gradle']:.2f}s, "
                      f"Tandoor {stats['median_seconds']['tandoor']:.2f}s, "
                      f"{stats['saved_percent']:.1f}% saved, 75% target met **{stats['target_met']}**", file=summary)
    finally:
        report.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or not __debug__:
        raise SystemExit("Use a dedicated GitHub-hosted runner with Python assertions enabled")
    token = os.environ.pop("GH_TOKEN")
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as tmp:
        benchmark(Path(tmp), Path("upstream").resolve(), Path("ddg-fresh.json"),
                  os.environ["FRESH_DUCKDUCKGO"], token)
