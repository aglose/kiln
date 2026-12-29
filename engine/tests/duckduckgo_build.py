"""Build a fresh, strictly imported copy of the pinned DuckDuckGo project."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import tempfile
from xml.etree import ElementTree
from zipfile import ZipFile

from duckduckgo import compare_graph
from import_ci import tandoor

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")

REVISION = "ab60c8c98e1cb9a130389416463ecaf555cec655"
MODULE = Path("privacy-config/privacy-config-internal")
PATCH_DIR = Path("config-patches")
SCRIPT_SHA = "83d93e0d28dceff0e8257f6cdd60aa1c9857319552003c8ddba116a082a0fa0e"
PATCHES = {"second.json": b'{"value":2}\n', "first.json": b'{"value":1}\n'}

# (module_path, relative_dir, expected_test_count, gradle_test_task)
COMMON_TEST_MODULES = (
    (":settings-api", "settings/settings-api", 14, "testDebugUnitTest"),
    (":voice-search-store", "voice-search/voice-search-store", 5, "testDebugUnitTest"),
    (":web-compat-store", "web-compat/web-compat-store", 3, "testDebugUnitTest"),
    (":cookies-store", "cookies/cookies-store", 7, "testDebugUnitTest"),
    (":user-agent-store", "user-agent/user-agent-store", 6, "testDebugUnitTest"),
)
INTERNAL_TEST_MODULES = (
    (":privacy-config-internal", str(MODULE), 16, "testDebugUnitTest"),
)


def test_modules(variant):
    """Return the unit test modules compared against Gradle for `variant`."""
    if variant == "internalDebug":
        return (*COMMON_TEST_MODULES, *INTERNAL_TEST_MODULES)
    if variant == "playDebug":
        return COMMON_TEST_MODULES
    return ()


def gradle_test_tasks(targets):
    """Build Gradle task paths for Android (`testDebugUnitTest`) and pure-JVM (`test`) modules."""
    return [f"{module}:{task}" for module, _directory, _count, task in targets]


def gradle_reference_args(targets):
    """Gradle arguments that make the reference run execute every unit test.

    DuckDuckGo enables Develocity Predictive Test Selection by default and pulls from its
    anonymously readable remote build cache, so `testDebugUnitTest` can be restored FROM-CACHE
    with a subset of the tests. Turn both off and force the test tasks to run.
    """
    args = ["--no-build-cache", "-Dpts.enabled=false"]
    for task in gradle_test_tasks(targets):
        args += [task, "--rerun"]
    return args


def gradle_results_dir(root, directory, task="testDebugUnitTest"):
    """Locate Gradle's JUnit XML output directory for a unit test task."""
    return root / directory / "build/test-results" / task


def snapshot(module, patches):
    """Replace this revision's imperative copyConfigPatches doLast task with a declarative Copy task."""
    script = module / "build.gradle"
    if hashlib.sha256(script.read_bytes()).hexdigest() != SCRIPT_SHA:
        raise ValueError("Review the changed copyConfigPatches task before migrating")
    generated = module / "build/generated/assets/configPatches"
    assets = module / "src/main/assets"
    patch_dir = module / PATCH_DIR
    files = list(generated.iterdir()) if generated.exists() else []
    if assets.exists() or patch_dir.exists() or {p.name: p.read_bytes() for p in files} != patches:
        raise ValueError("Unexpected config patch output or preexisting assets")
    if files:
        patch_dir.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(generated, patch_dir)
    elif generated.exists():
        shutil.rmtree(generated)
    # Keep the existing BuildConfig calculation and generated assets wiring,
    # replacing only the imperative doLast closure with a declarative Copy task.
    prefix, rest = script.read_text().split("def getConfigPatchFiles() {")
    android = rest.split("\nandroid {", 1)[1].split("tasks.register('copyConfigPatches')")[0]
    build_config_paths = ", ".join(f"file('{PATCH_DIR.as_posix()}/{name}').absolutePath" for name in patches)
    copy_from = ", ".join(f"file('{PATCH_DIR.as_posix()}/{name}')" for name in patches)
    script.write_text(prefix + """def getConfigPatchFiles() {
    if (rootProject.hasProperty('config_patches') || file('local.properties').exists()) {
        throw new GradleException("Run the migration again to change patches")
    }
    return [""" + build_config_paths + """].join(',')
}

android {""" + android + """tasks.register('copyConfigPatches', Copy) {
    from([""" + copy_from + """])
    into(layout.buildDirectory.dir("generated/assets/configPatches"))
}

android.sourceSets.main.assets.srcDirs += layout.buildDirectory.dir("generated/assets/configPatches").get().asFile.path

afterEvaluate {
    tasks.matching { it.name.contains('mergeAssets') }.configureEach { task ->
        task.dependsOn copyConfigPatches
    }

    tasks.matching { it.name.contains('preBuild') }.configureEach { task ->
        task.dependsOn copyConfigPatches
    }
}
""")


def patch_inputs(paths):
    """Only names safe in the pinned Groovy literals and comma-separated BuildConfig."""
    patches = {}
    seen = set()
    for path in paths:
        if not re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_.-]*\.json", path.name):
            raise ValueError(f"Unsupported JSON patch name: {path.name}")
        if path.name.lower() in seen:
            raise ValueError(f"Duplicate patch name: {path.name}")
        seen.add(path.name.lower())
        patches[path.name] = path.read_bytes()
    return patches


def gradle_reference(root, targets, paths):
    # Pin the task inputs even if a user Gradle property overrides the module file.
    subprocess.run(["./gradlew", "--no-configuration-cache", "--no-scan", "--quiet",
                    "-Pconfig_patches=" + ",".join(paths),
                    ":privacy-config-internal:copyConfigPatches", *gradle_reference_args(targets)],
                   cwd=root, check=True)


def track_version(root):
    # versioning.gradle reads this file outside conventional Gradle directories.
    with (root / "gradle/tandoor-inputs.txt").open("x") as inputs:
        inputs.write("app/version/version.properties\n")


def original_generator_reference(root, targets):
    """Keep the pinned internalDebug generator and its inputs live across offline edits."""
    if "ORG_GRADLE_PROJECT_config_patches" in os.environ:
        raise ValueError("Unset ORG_GRADLE_PROJECT_config_patches to use the fixture's module inputs")
    module = root / MODULE
    script = module / "build.gradle"
    local = module / "local.properties"
    patch_dir = module / PATCH_DIR
    generated = module / "build/generated/assets/configPatches"
    if hashlib.sha256(script.read_bytes()).hexdigest() != SCRIPT_SHA:
        raise ValueError("Review the changed copyConfigPatches task before building")
    if any(p.exists() or p.is_symlink() for p in (local, patch_dir, generated, module / "src/main/assets")):
        raise ValueError("Expected a fresh checkout without config patch inputs or outputs")
    paths = [str(patch_dir.resolve() / name) for name in PATCHES]
    if any(not path.isascii() or any(c in path for c in ",\\\r\n") for path in paths):
        raise ValueError("Expected absolute ASCII patch paths without commas, backslashes or line breaks")
    patch_dir.mkdir()
    for name, data in PATCHES.items():
        (patch_dir / name).write_bytes(data)
    with local.open("x", encoding="ascii") as properties:
        properties.write("config_patches=" + ",".join(paths) + "\n")
    gradle_reference(root, targets, paths)
    if hashlib.sha256(script.read_bytes()).hexdigest() != SCRIPT_SHA:
        raise ValueError("Gradle changed the original copyConfigPatches script")
    if (generated.is_symlink() or not generated.is_dir()
            or {p.name for p in generated.iterdir()} != PATCHES.keys()
            or any(p.is_symlink() or not p.is_file() or p.read_bytes() != PATCHES[p.name]
                   for p in generated.iterdir())):
        raise ValueError("Unexpected config patch output from Gradle")
    # Tandoor must package the inputs itself, without Gradle's generated files.
    for name in PATCHES:
        (generated / name).unlink()
    generated.rmdir()
    track_version(root)


def migrate(root, patches, targets=None):
    if targets is None:
        targets = (*COMMON_TEST_MODULES, *INTERNAL_TEST_MODULES) if patches else COMMON_TEST_MODULES
    # Never write caller-supplied filenames alongside a persistent destination.
    with tempfile.TemporaryDirectory(prefix="ddg-input-") as tmp:
        paths = []
        for name, data in patches.items():
            if Path(name).name != name:
                raise ValueError("Expected a patch basename")
            path = Path(tmp).resolve() / name
            if "," in str(path):
                raise ValueError("Gradle patch paths cannot contain commas")
            with path.open("xb") as f:
                f.write(data)
            paths.append(str(path))
        gradle_reference(root, targets, paths)
    snapshot(root / MODULE, patches)
    track_version(root)
    if patches:
        # The importer keeps dynamically computed strings out of XDL.
        with (root / "local.properties").open("x") as local:
            local.write("CONFIG_PATCHES=" + ",".join(patches) + "\n")


def verify_apk(apk, patches):
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    subprocess.run([tools / "apksigner", "verify", apk], check=True)
    subprocess.run([tools / "zipalign", "-c", "4", apk], check=True)
    badging = subprocess.check_output([tools / "aapt2", "dump", "badging", apk], text=True)
    assert "package: name='com.duckduckgo.mobile.android.debug'" in badging, badging[:200]
    with ZipFile(apk) as archive:
        abis = {path.split("/")[1] for path in archive.namelist()
                if path.startswith("lib/") and path.endswith("/libhttps-bloom-lib.so")}
        assert abis == {"arm64-v8a", "armeabi-v7a", "x86", "x86_64"}, abis
        for name in PATCHES:
            entry = "assets/" + name
            assert archive.namelist().count(entry) == int(name in patches), name
            if name in patches:
                assert archive.read(entry) == patches[name], name


def dex_keys(store):
    return {p.name for p in (store / "dex").glob("*") if p.is_dir()}


def conversions(report):
    # Exclude the project's module, resource and synthetic dex steps.
    return sum(s["step"].endswith(" dex") and not s["step"].startswith(":")
               for s in report["steps"])


def compare_dex(restored, before, after, required, initial_count, *, cache_hit=False):
    # Count distinct requests including cache hits, excluding unrelated entries.
    assert required, "No library dex keys in build report"
    assert restored <= before, "Restored dex entries disappeared before the build"
    assert required <= after, f"Missing dex output keys: {sorted(required - after)[:10]}"
    generated = required - before
    assert after - before == generated, sorted((after - before) ^ generated)[:10]
    assert initial_count == len(generated), (initial_count, len(generated))
    from_cache = required & restored
    from_play = required & (before - restored)
    summary = (f"External dex conversions for internalDebug: {len(required)} required, "
               f"{len(from_cache)} reused from the restored CI cache, "
               f"{len(from_play)} reused from playDebug, {initial_count} executed")
    print(summary, flush=True)
    if cache_hit and from_cache != required:
        raise AssertionError("Exact CI cache hit did not supply all required internalDebug conversions")
    if restored and not from_cache:
        raise AssertionError("Restored dex cache supplied no internalDebug conversions")
    return summary


def compare_clean(root, variant, apk, edited, required):
    store = Path(os.environ["TANDOOR_STORE"]).resolve()
    # Keep import metadata, the original incremental tree and the signing
    # identity. Only downloaded artifacts are shared with the clean store.
    with tempfile.TemporaryDirectory(dir=root.parent) as workspace:
        out = Path(workspace) / "out"
        fresh = Path(workspace) / "store"
        fresh.mkdir()
        (fresh / "files").symlink_to(store / "files", target_is_directory=True)
        env = dict(os.environ, TANDOOR_OUT=str(out), TANDOOR_STORE=str(fresh))
        clean = tandoor(root, variant, "build", "--once", "--locked", "--offline", env=env)
        rebuilt = root / clean["apk"]
        assert rebuilt.resolve().is_relative_to(out.resolve()), rebuilt
        assert clean["signed"] and any(s["step"] == ":app apk" for s in clean["steps"])
        digest = hashlib.sha256(rebuilt.read_bytes()).hexdigest()
        if digest != edited:
            def entries(path):
                with ZipFile(path) as archive:
                    return {f.filename: (f.CRC, f.file_size) for f in archive.infolist()}
            left, right = entries(apk), entries(rebuilt)
            changed = sorted(k for k in left.keys() | right.keys() if left.get(k) != right.get(k))
            raise AssertionError(f"Edited APK {edited} differs from clean {digest}. "
                                 f"Entries with different size or CRC: {changed[:20]}")
        print(f"Edited {variant} APK matched a clean offline build byte for byte, SHA-256 {digest}",
              flush=True)
        assert dex_keys(fresh) == required, "Clean build used different external dex keys"
        assert conversions(clean) == len(required), "Clean conversion count differs from reported keys"


def edit_patch(root, variant, apk, digest, baseline=None):
    patch = root / MODULE / PATCH_DIR / "second.json"
    original = patch.read_bytes()
    for content in (b'{"value":42}\n', original):
        patch.write_bytes(content)
        report = tandoor(root, variant, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in report["steps"]] == [":privacy-config-internal assets", ":app apk"], report["steps"][:5]
        with ZipFile(apk) as archive:
            assert archive.read("assets/second.json") == content
        if content != original:
            edited = hashlib.sha256(apk.read_bytes()).hexdigest()
            assert edited != digest, "Config edit did not change the APK"
            if baseline is not None:
                compare_clean(root, variant, apk, edited, baseline)
    assert hashlib.sha256(apk.read_bytes()).hexdigest() == digest
    print("Editing and restoring a patch only reran generated assets and APK packaging and restored its original checksum")


def passed(directory):
    xmls = sorted(directory.glob("TEST-*.xml"))
    assert xmls, f"No JUnit XML reports in {directory}"
    cases = []
    for xml in xmls:
        for test in ElementTree.parse(xml).iter("testcase"):
            assert not any(test.find(tag) is not None for tag in ("skipped", "failure", "error")), xml
            cases.append((test.attrib["classname"], test.attrib["name"]))
    return sorted(cases)


def compare_test_suite(root, variant, targets):
    """Run Tandoor tests offline for multiple modules and verify exact JUnit XML parity and warm reuse."""
    assert targets, "No unit test modules selected"
    modules = [module for module, _directory, _count, _task in targets]
    assert len(set(modules)) == len(modules), f"Duplicate test modules: {modules}"
    expected_total = sum(count for _module, _directory, count, _task in targets)
    tests = tandoor(root, variant, "test", *modules, "--once", "--locked", "--offline")
    assert (tests["passed"], tests["failed"], tests["skipped"]) == (expected_total, 0, 0), tests
    reported = {entry["module"]: entry for entry in tests["modules"]}
    assert set(reported) == set(modules), (sorted(reported), sorted(modules))
    for module, directory, count, task in targets:
        entry = reported[module]
        assert (entry["passed"], entry["failed"], entry["skipped"]) == (count, 0, 0), (module, entry)
        gradle = passed(gradle_results_dir(root, directory, task))
        actual = passed(root / entry["xml"])
        assert len(gradle) == count and gradle == actual, (module, gradle, actual)
    warm = tandoor(root, variant, "test", *modules, "--once", "--locked", "--offline")
    assert (warm["passed"], warm["failed"], warm["skipped"]) == (expected_total, 0, 0), warm
    warm_by_module = {entry["module"]: entry for entry in warm["modules"]}
    assert set(warm_by_module) == set(modules), (sorted(warm_by_module), sorted(modules))
    assert all(warm_by_module[m].get("same") is True for m in modules), warm["modules"]
    print(f"All {expected_total} tests across {len(targets)} modules ({', '.join(modules)}) "
          f"passed offline, matched Gradle XML, and reused warm results")


def compare_tests(root, variant, module, directory, count, task="testDebugUnitTest"):
    compare_test_suite(root, variant, [(module, directory, count, task)])


def build(root, variant, patches):
    lock = (root / "tandoor.lock").read_bytes()
    flags = ["--once", "--locked"]
    snapshot = os.environ.get("DDG_RESTORED_DEX_KEYS") if patches else None
    if snapshot:
        restored = set(Path(snapshot).read_text().splitlines())
        store = Path(os.environ["TANDOOR_STORE"])
        before = dex_keys(store)
        flags.append("--steps")
    cold = tandoor(root, variant, "build", *flags)
    assert cold["signed"] and cold["steps"]
    apk = root / cold["apk"]
    verify_apk(apk, patches)
    digest = hashlib.sha256(apk.read_bytes()).hexdigest()
    misses = conversions(cold)
    baseline = None
    if snapshot:
        required = set(cold["libraryDexKeys"])
        summary = compare_dex(restored, before, dex_keys(store), required, misses,
                              cache_hit=os.getenv("DDG_DEX_CACHE_HIT") == "true")
        if path := os.getenv("GITHUB_STEP_SUMMARY"):
            with open(path, "a") as output:
                print(summary, file=output)
        if os.getenv("COMPARE_CLEAN", "true") == "true":
            baseline = required
    print(f"{variant} built in {cold['seconds']:.1f}s, {misses} external libraries dexed, "
          f"APK SHA-256 {digest}", flush=True)
    warm = tandoor(root, variant, "build", *flags, "--offline")
    assert hashlib.sha256((root / warm["apk"]).read_bytes()).hexdigest() == digest
    print(f"Unchanged offline build ran {len(warm['steps'])} of {warm['planned']} steps", flush=True)
    assert not warm["steps"], warm["steps"][:5]
    if patches:
        path = "com/duckduckgo/privacy/config/internal/BuildConfig.java"
        gradle = root / MODULE / "build/generated/source/buildConfig/debug" / path
        generated = root / ".tandoor" / variant / "privacy-config-internal/generated/java" / path
        field = f'CONFIG_PATCHES = "{",".join(patches)}"'
        assert field in gradle.read_text() and field in generated.read_text()
        edit_patch(root, variant, apk, digest, baseline)
    targets = test_modules(variant)
    if targets:
        compare_test_suite(root, variant, targets)
    assert (root / "tandoor.lock").read_bytes() == lock
    return apk


def checkout(source, root, revision=REVISION):
    subprocess.run(["git", "clone", "--quiet", "--depth", "1", source.as_uri(), root], check=True)
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip() != revision:
        raise ValueError("Expected DuckDuckGo revision " + revision)
    subprocess.run(["git", "submodule", "update", "--init", "--depth", "1"], cwd=root, check=True)
    os.environ.update(TANDOOR_STRICT_IMPORT="1", ORG_GRADLE_PROJECT_useProprietaryFont="false")


def prepare(source, root, variant, revision=REVISION, *, patches=None, original_generator=False):
    if original_generator and (variant != "internalDebug" or revision != REVISION or patches is not None):
        raise ValueError("The original generator check requires the pinned internalDebug fixture")
    checkout(source, root, revision)
    if patches is None:
        patches = PATCHES if variant == "internalDebug" else {}
    if original_generator:
        original_generator_reference(root, test_modules(variant))
    else:
        migrate(root, patches, targets=test_modules(variant))
    imported = tandoor(root, variant, "import")
    assert imported["variant"] == variant and not imported["gaps"]
    compare_graph(root, variant)
    if variant == "playDebug" and revision == REVISION:
        assert not imported["order"], imported["order"][:5]
    # Check the saved migration without another Gradle invocation. Import
    # reports order separately, while strict comparison fails on it too.
    lock = (root / "tandoor.lock").read_bytes()
    check = subprocess.run(["tandoor", "check", "--model", ".tandoor/gradle.json", "--offline",
                            "--variant", variant, "--json"], cwd=root, text=True, stdout=subprocess.PIPE)
    report = json.loads(check.stdout)
    assert check.returncode == int(bool(imported["order"])), check.stdout[:1800]
    assert report["ok"] == (not imported["order"]) and report["variant"] == variant
    assert report["gaps"] == [] and report["order"] == imported["order"], check.stdout[:1800]
    assert (root / "tandoor.lock").read_bytes() == lock
    print(f"{variant} strict comparison found {len(report['order'])} class path order differences")
    xdl = (root / MODULE / "tandoor.xdl").read_text()
    assert "generatedAssets" in xdl and "copyConfigPatches:" in xdl, xdl
    if original_generator:
        model = json.loads((root / ".tandoor/gradle.json").read_text())
        module = next(m for m in model["modules"] if m["path"] == ":privacy-config-internal")
        rule, = [r for r in module["generatedAssets"] if r["name"] == "copyConfigPatches"]
        assert rule["from"] == [str((root / MODULE / PATCH_DIR).resolve() / name) for name in PATCHES], (
            "Gradle did not select the fixture patches in order. Check for a config_patches override."
        )
        assert 'copyConfigPatches: { fromProperty "config_patches" }' in xdl, xdl
        assert 'CONFIG_PATCHES: { assetNames "copyConfigPatches" }' in xdl, xdl
        assert not (root / MODULE / "build/generated/assets/configPatches").exists()
    else:
        expected = '{ localProperty "CONFIG_PATCHES" }' if patches else '""'
        assert f"CONFIG_PATCHES: {expected}" in xdl
        if patches:
            for name in patches:
                assert f'"{PATCH_DIR.as_posix()}/{name}"' in xdl, xdl
        else:
            assert "from []" in xdl, xdl
    if os.environ.get("GITHUB_ACTIONS") == "true":
        subprocess.run(["./gradlew", "--stop"], cwd=root, check=True)
    return patches


def run(source, root, variant):
    patches = prepare(source, root, variant, original_generator=variant == "internalDebug")
    return build(root, variant, patches)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--variant", choices=["playDebug", "internalDebug"], default="playDebug")
    parser.add_argument("--save-apk", type=Path, help="Keep the verified APK for an emulator test")
    parser.add_argument("--migrate-to", type=Path, help="Keep a fresh strictly imported clone at a new path")
    parser.add_argument("--patch", type=Path, action="append", default=[], help="Ordered JSON input for --migrate-to internalDebug")
    args = parser.parse_args()
    if args.patch and (not args.migrate_to or args.variant != "internalDebug"):
        parser.error("--patch requires --migrate-to and --variant internalDebug")
    if args.migrate_to:
        dest = args.migrate_to.resolve()
        if (args.save_apk or args.migrate_to.is_symlink() or dest.exists()
                or args.source.resolve() in dest.parents):
            parser.error("Choose a new destination outside the source and omit --save-apk")
        prepare(args.source.resolve(), dest, args.variant, patches=patch_inputs(args.patch))
        print(f"Imported {args.variant} in {dest}. Build with tandoor build :app --variant {args.variant} --locked")
        raise SystemExit(0)
    with tempfile.TemporaryDirectory() as workspace:
        apk = run(args.source.resolve(), Path(workspace).resolve() / "project", args.variant)
        if args.save_apk:
            with args.save_apk.open("xb") as target, apk.open("rb") as source:
                shutil.copyfileobj(source, target)
