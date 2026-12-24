"""Build a fresh, strictly imported copy of the pinned DuckDuckGo project."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from xml.etree import ElementTree
from zipfile import ZipFile

from duckduckgo import compare_graph

REVISION = "ab60c8c98e1cb9a130389416463ecaf555cec655"
MODULE = Path("privacy-config/privacy-config-internal")
SCRIPT_SHA = "83d93e0d28dceff0e8257f6cdd60aa1c9857319552003c8ddba116a082a0fa0e"
PATCHES = {"second.json": b'{"value":2}\n', "first.json": b'{"value":1}\n'}


def snapshot(module, patches):
    """Freeze this revision's Gradle output as ordinary inputs to both builders."""
    script = module / "build.gradle"
    if hashlib.sha256(script.read_bytes()).hexdigest() != SCRIPT_SHA:
        raise ValueError("Review the changed copyConfigPatches task before migrating")
    generated = module / "build/generated/assets/configPatches"
    assets = module / "src/main/assets"
    files = list(generated.iterdir()) if generated.exists() else []
    if assets.exists() or {p.name: p.read_bytes() for p in files} != patches:
        raise ValueError("Unexpected config patch output or preexisting assets")
    if files:
        assets.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(generated, assets)
    # Keep the existing BuildConfig calculation, including patch order. Refuse
    # changes to this frozen fixture's inputs instead of silently ignoring them.
    prefix, rest = script.read_text().split("def getConfigPatchFiles() {")
    android = rest.split("\nandroid {", 1)[1].split("tasks.register('copyConfigPatches')")[0]
    paths = ", ".join(f"file('src/main/assets/{name}').absolutePath" for name in patches)
    script.write_text(prefix + """def getConfigPatchFiles() {
    if (rootProject.hasProperty('config_patches') || file('local.properties').exists()) {
        throw new GradleException("Run the migration again to change patches")
    }
    return [""" + paths + """].join(',')
}

android {""" + android)


def migrate(root, patches):
    paths = []
    for name, data in patches.items():
        path = root.parent / name
        path.write_bytes(data)
        paths.append(str(path))
    tests = [":settings-api:testDebugUnitTest"]
    if patches:
        tests.append(":privacy-config-internal:testDebugUnitTest")
    subprocess.run(["./gradlew", "--no-configuration-cache", "--no-scan", "--quiet",
                    "-Pconfig_patches=" + ",".join(paths),
                    ":privacy-config-internal:copyConfigPatches", *tests], cwd=root, check=True)
    snapshot(root / MODULE, patches)
    if patches:
        # The importer keeps dynamically computed strings out of XDL.
        with (root / "local.properties").open("x") as local:
            local.write("CONFIG_PATCHES=" + ",".join(patches) + "\n")


def kiln(root, variant, *command, env=None):
    result = subprocess.run(["kiln", *command, "--variant", variant, "--json"],
                            cwd=root, text=True, stdout=subprocess.PIPE, env=env)
    data = json.loads(result.stdout)
    if result.returncode or not data["ok"]:
        # Repeated per-module diagnostics can hide lint's final error.
        detail = result.stdout
        if len(detail) > 6000:
            detail = detail[:3000] + "\n...\n" + detail[-3000:]
        raise RuntimeError(f"{command[0]} failed\n{detail}")
    return data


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


def compare_dex(restored, before, after, required, initial_count, clean_count):
    # Each shared D8 conversion creates one content-addressed directory. An
    # empty dex store reveals exactly which keys this particular variant uses.
    assert required and len(required) == clean_count, (len(required), clean_count)
    assert restored <= before, "Restored dex entries disappeared before the build"
    assert required <= after, f"Missing dex output keys: {sorted(required - after)[:10]}"
    generated = required - before
    assert after - before == generated, sorted((after - before) ^ generated)[:10]
    assert initial_count == len(generated), (initial_count, len(generated))
    from_cache = required & restored
    from_play = required & (before - restored)
    print(f"External dex conversions for internalDebug: {clean_count} required, "
          f"{len(from_cache)} reused from the restored CI cache, "
          f"{len(from_play)} reused from playDebug, {initial_count} executed", flush=True)
    if restored and not from_cache:
        raise AssertionError("Restored dex cache supplied no internalDebug conversions")


def compare_clean(root, variant, apk, edited, baseline):
    restored, before, initial_count = baseline
    store = Path(os.environ["KILN_STORE"]).resolve()
    after = dex_keys(store)
    # Keep import metadata, the original incremental tree and the signing
    # identity. Only downloaded artifacts are shared with the clean store.
    with tempfile.TemporaryDirectory(dir=root.parent) as workspace:
        out = Path(workspace) / "out"
        fresh = Path(workspace) / "store"
        fresh.mkdir()
        (fresh / "files").symlink_to(store / "files", target_is_directory=True)
        env = dict(os.environ, KILN_OUT=str(out), KILN_STORE=str(fresh))
        clean = kiln(root, variant, "build", "--once", "--locked", "--offline", env=env)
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
        compare_dex(restored, before, after, dex_keys(fresh), initial_count, conversions(clean))


def edit_patch(root, variant, apk, digest, baseline=None):
    patch = root / MODULE / "src/main/assets/second.json"
    original = patch.read_bytes()
    for content in (b'{"value":42}\n', original):
        patch.write_bytes(content)
        report = kiln(root, variant, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in report["steps"]] == [":app apk"], report["steps"][:5]
        with ZipFile(apk) as archive:
            assert archive.read("assets/second.json") == content
        if content != original:
            edited = hashlib.sha256(apk.read_bytes()).hexdigest()
            assert edited != digest, "Config edit did not change the APK"
            if baseline is not None:
                compare_clean(root, variant, apk, edited, baseline)
    assert hashlib.sha256(apk.read_bytes()).hexdigest() == digest
    print("Editing and restoring a patch only repackaged the APK and restored its original checksum")


def passed(directory):
    cases = []
    for xml in directory.glob("TEST-*.xml"):
        for test in ElementTree.parse(xml).iter("testcase"):
            assert not any(test.find(tag) is not None for tag in ("skipped", "failure", "error")), xml
            cases.append((test.attrib["classname"], test.attrib["name"]))
    return sorted(cases)


def compare_tests(root, variant, module, directory, count):
    tests = kiln(root, variant, "test", module, "--once", "--locked", "--offline")
    assert (tests["passed"], tests["failed"], tests["skipped"]) == (count, 0, 0)
    gradle = passed(root / directory / "build/test-results/testDebugUnitTest")
    actual = passed(root / tests["modules"][0]["xml"])
    assert len(gradle) == count and gradle == actual, (gradle, actual)
    print(f"All {count} {module} tests passed offline and matched Gradle")


def build(root, variant, patches):
    lock = (root / "kiln.lock").read_bytes()
    flags = ["--once", "--locked"]
    snapshot = os.environ.get("DDG_RESTORED_DEX_KEYS") if patches else None
    if snapshot:
        restored = set(Path(snapshot).read_text().splitlines())
        before = dex_keys(Path(os.environ["KILN_STORE"]))
    cold = kiln(root, variant, "build", *flags)
    assert cold["signed"] and cold["steps"]
    apk = root / cold["apk"]
    verify_apk(apk, patches)
    digest = hashlib.sha256(apk.read_bytes()).hexdigest()
    misses = conversions(cold)
    print(f"{variant} built in {cold['seconds']:.1f}s, {misses} external libraries dexed, "
          f"APK SHA-256 {digest}", flush=True)
    warm = kiln(root, variant, "build", *flags, "--offline")
    assert hashlib.sha256((root / warm["apk"]).read_bytes()).hexdigest() == digest
    print(f"Unchanged offline build ran {len(warm['steps'])} of {warm['planned']} steps", flush=True)
    assert not warm["steps"], warm["steps"][:5]
    if patches:
        path = "com/duckduckgo/privacy/config/internal/BuildConfig.java"
        gradle = root / MODULE / "build/generated/source/buildConfig/debug" / path
        generated = root / ".kiln" / variant / "privacy-config-internal/generated/java" / path
        field = f'CONFIG_PATCHES = "{",".join(patches)}"'
        assert field in gradle.read_text() and field in generated.read_text()
        baseline = (restored, before, misses) if snapshot else None
        edit_patch(root, variant, apk, digest, baseline)
        compare_tests(root, variant, ":privacy-config-internal", MODULE, 16)
    compare_tests(root, variant, ":settings-api", "settings/settings-api", 14)
    assert (root / "kiln.lock").read_bytes() == lock
    return apk


def checkout(source, root):
    subprocess.run(["git", "clone", "--quiet", "--depth", "1", source.as_uri(), root], check=True)
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip() != REVISION:
        raise ValueError("Expected DuckDuckGo revision " + REVISION)
    subprocess.run(["git", "submodule", "update", "--init", "--depth", "1"], cwd=root, check=True)
    os.environ.update(KILN_STRICT_IMPORT="1", ORG_GRADLE_PROJECT_useProprietaryFont="false")


def prepare(source, root, variant):
    checkout(source, root)
    patches = PATCHES if variant == "internalDebug" else {}
    migrate(root, patches)
    imported = kiln(root, variant, "import")
    assert imported["variant"] == variant and not imported["gaps"]
    compare_graph(root, variant)
    expected = '{ localProperty "CONFIG_PATCHES" }' if patches else '""'
    assert f"CONFIG_PATCHES: {expected}" in (root / MODULE / "kiln.xdl").read_text()
    if os.environ.get("GITHUB_ACTIONS") == "true":
        subprocess.run(["./gradlew", "--stop"], cwd=root, check=True)
    return patches


def run(source, root, variant):
    patches = prepare(source, root, variant)
    return build(root, variant, patches)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--variant", choices=["playDebug", "internalDebug"], default="playDebug")
    parser.add_argument("--save-apk", type=Path, help="Keep the verified APK for an emulator test")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as workspace:
        apk = run(args.source.resolve(), Path(workspace).resolve() / "project", args.variant)
        if args.save_apk:
            with args.save_apk.open("xb") as target, apk.open("rb") as source:
                shutil.copyfileobj(source, target)
