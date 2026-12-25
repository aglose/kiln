"""End-to-end verification of deterministic generated assets in Kiln and Gradle import."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile


def kiln(root, *args, env=None, ok=True):
    result = subprocess.run(["kiln", *args, "--json"], cwd=root, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == ok, (result.returncode, report, result.stderr)
    return report


def check_engine():
    with TemporaryDirectory() as directory:
        root = Path(directory) / "example"
        shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                        ignore=shutil.ignore_patterns(".kiln"))
        greeting = root / "greeting"
        patches = greeting / "patches"
        patches.mkdir()
        (patches / "first.json").write_bytes(b'{"v":1}\n')
        (patches / "second.json").write_bytes(b'{"v":2}\n')
        tree = greeting / "tree"
        (tree / "keep").mkdir(parents=True)
        (tree / "skip").mkdir(parents=True)
        (tree / "keep/nested.json").write_bytes(b'{"nested":true}\n')
        (tree / "skip/ignored.json").write_bytes(b'{"ignored":true}\n')
        (tree / "top.json").write_bytes(b'{"top":true}\n')
        (tree / "top.tmp").write_bytes(b'tmp\n')
        (root / "local.properties").write_text("config_patches=patches/second.json,patches/first.json\n", encoding="utf-8")

        xdl = greeting / "kiln.xdl"
        original_xdl = xdl.read_text(encoding="utf-8")
        xdl.write_text(original_xdl.rstrip()[:-1] + """
  generatedAssets [
    configPatches: { fromList { localProperty "config_patches", otherwise "" } },
    filtered: { from ["tree"], into "cfg", include ["**/*.json"], exclude ["skip/", "top.json"], flatten true },
    rootOnly: { from ["tree"], into "root", include ["*.json", "*.tmp"], exclude ["*.tmp"] },
  ]
}
""", encoding="utf-8")

        cold = kiln(root, "build", "--once", "--locked")
        apk = root / cold["apk"]
        assert any(s["step"] == ":greeting assets" for s in cold["steps"]), cold["steps"]
        with ZipFile(apk) as archive:
            assert archive.read("assets/first.json") == b'{"v":1}\n'
            assert archive.read("assets/second.json") == b'{"v":2}\n'
            assert archive.read("assets/cfg/nested.json") == b'{"nested":true}\n'
            assert archive.read("assets/root/top.json") == b'{"top":true}\n'
            assert "assets/cfg/ignored.json" not in archive.namelist()
            assert "assets/root/top.tmp" not in archive.namelist()
            assert "assets/root/keep/nested.json" not in archive.namelist()
        baseline_sha = hashlib.sha256(apk.read_bytes()).hexdigest()

        # Unchanged rebuild runs zero steps and preserves APK bytes.
        warm = kiln(root, "build", "--once", "--locked", "--offline")
        assert not warm["steps"], warm["steps"]
        assert hashlib.sha256(apk.read_bytes()).hexdigest() == baseline_sha

        # Editing a generated asset input reruns only :greeting assets and :app apk,
        # and matches a clean build in a fresh output directory byte for byte.
        second = patches / "second.json"
        second.write_bytes(b'{"v":42}\n')
        edited = kiln(root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in edited["steps"]] == [":greeting assets", ":app apk"], edited["steps"]
        edited_sha = hashlib.sha256(apk.read_bytes()).hexdigest()
        assert edited_sha != baseline_sha
        with ZipFile(apk) as archive:
            assert archive.read("assets/second.json") == b'{"v":42}\n'

        clean_out = Path(directory) / "clean-out"
        clean = kiln(root, "build", "--once", "--locked", "--offline",
                     env=dict(os.environ, KILN_OUT=str(clean_out)))
        clean_apk = root / clean["apk"]
        assert clean_apk.resolve().is_relative_to(clean_out.resolve())
        clean_sha = hashlib.sha256(clean_apk.read_bytes()).hexdigest()
        assert clean_sha == edited_sha, (clean_sha, edited_sha)

        # Reverting the input restores the exact original APK checksum.
        second.write_bytes(b'{"v":2}\n')
        reverted = kiln(root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in reverted["steps"]] == [":greeting assets", ":app apk"], reverted["steps"]
        assert hashlib.sha256(apk.read_bytes()).hexdigest() == baseline_sha

        # Duplicate output filenames and missing sources are refused loudly.
        dup = greeting / "dup"
        dup.mkdir()
        (dup / "second.json").write_bytes(b'{"dup":true}\n')
        (root / "local.properties").write_text("config_patches=patches/second.json,dup/second.json\n", encoding="utf-8")
        dup_fail = kiln(root, "build", "--once", "--locked", "--offline", ok=False)
        assert "duplicate generated asset" in json.dumps(dup_fail), dup_fail

        (root / "local.properties").write_text("config_patches=patches/missing.json\n", encoding="utf-8")
        missing_fail = kiln(root, "build", "--once", "--locked", "--offline", ok=False)
        assert "missing generated asset" in json.dumps(missing_fail), missing_fail

        # Removing generatedAssets cleans stale staged outputs and removes entries from the APK.
        (root / "local.properties").unlink()
        xdl.write_text(original_xdl, encoding="utf-8")
        cleaned = kiln(root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in cleaned["steps"]] == [":greeting assets", ":app apk"], cleaned["steps"]
        with ZipFile(apk) as archive:
            for name in ("assets/first.json", "assets/second.json", "assets/cfg/nested.json"):
                assert name not in archive.namelist(), name
    print("Engine generatedAssets checks passed (cold, warm, edit, clean byte-for-byte, revert, errors, cleanup)")


def check_gradle_import(gradle_bin):
    """Verify model.init.gradle accepts only pure declarative Copy/Sync asset tasks."""
    script = Path(__file__).resolve().parents[1] / "import/model.init.gradle"
    with TemporaryDirectory() as directory:
        root = Path(directory)
        model = root / "model.json"
        (root / "settings.gradle").write_text("""\
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "assets-import"
include ":app"
""", encoding="utf-8")
        (root / "build.gradle").write_text("""\
buildscript {
    repositories { google(); mavenCentral() }
    dependencies { classpath "com.android.tools.build:gradle:8.13.0" }
}
""", encoding="utf-8")
        (root / "app/src/main").mkdir(parents=True)
        (root / "app/src/main/AndroidManifest.xml").write_text("<manifest><application/></manifest>", encoding="utf-8")
        (root / "app/patches").mkdir(parents=True)
        (root / "app/patches/a.json").write_text('{"a":1}\n', encoding="utf-8")
        (root / "app/build/intermediate").mkdir(parents=True)
        (root / "app/build/intermediate/gen.json").write_text('{"g":1}\n', encoding="utf-8")
        (root / "app/build.gradle").write_text("""\
plugins { id "com.android.application" }
android {
    namespace "org.example.assets"
    compileSdk 36
    defaultConfig {
        applicationId "org.example.assets"
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1"
    }
}
def cleanCopy = tasks.register("copyDeclarative", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/declarative"))
    include("*.json")
    exclude("*.tmp")
}
def emptySync = tasks.register("syncEmpty", Sync) {
    from([])
    into(layout.buildDirectory.dir("generated/assets/empty"))
}
def onlyIfCopy = tasks.register("copyOnlyIf", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/onlyIf"))
    onlyIf { false }
}
def releaseOnlyCopy = tasks.register("copyReleaseOnly", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/releaseOnly"))
}
def debugOnlyCopy = tasks.register("copyDebugOnly", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/debugOnly"))
}
def filteredCopy = tasks.register("copyFiltered", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/filtered"))
    filter { it }
}
def closureInclude = tasks.register("copyClosureInclude", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/closureInc"))
    include { it.name.endsWith(".json") }
}
def doLastCopy = tasks.register("copyDoLast", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/doLast"))
    doLast { throw new GradleException("must not execute") }
}
def upstream = tasks.register("upstreamGen") {
    doLast { throw new GradleException("must not execute") }
}
def chainedCopy = tasks.register("copyChained", Copy) {
    dependsOn upstream
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/chained"))
}
def fromBuildCopy = tasks.register("copyFromBuild", Copy) {
    from(file("build/intermediate/gen.json"))
    into(layout.buildDirectory.dir("generated/assets/fromBuild"))
}
def imperativeTask = tasks.register("copyImperative") {
    doLast { throw new GradleException("must not execute") }
}
["declarative", "empty", "onlyIf", "filtered", "closureInc", "doLast", "chained", "fromBuild"].each { dir ->
    android.sourceSets.main.assets.srcDirs += layout.buildDirectory.dir("generated/assets/$dir").get().asFile.path
}
android.sourceSets.release.assets.srcDirs += layout.buildDirectory.dir("generated/assets/releaseOnly").get().asFile.path
android.sourceSets.debug.assets.srcDirs += layout.buildDirectory.dir("generated/assets/debugOnly").get().asFile.path
afterEvaluate {
    tasks.named("preDebugBuild") {
        dependsOn cleanCopy, emptySync, onlyIfCopy, releaseOnlyCopy, debugOnlyCopy, filteredCopy, closureInclude, doLastCopy, chainedCopy, fromBuildCopy, imperativeTask
    }
}
""", encoding="utf-8")
        subprocess.run(
            [str(gradle_bin), "kilnModel", "-q", "--no-configuration-cache", "--no-daemon", "-I", str(script)],
            cwd=root,
            check=True,
            env=dict(os.environ, KILN_MODEL=str(model), KILN_VARIANT="debug"),
        )
        data = json.loads(model.read_text(encoding="utf-8"))
        app = next(m for m in data["modules"] if m["path"] == ":app")
        gen = {g["name"]: g for g in (app.get("generatedAssets") or [])}
        assert sorted(gen) == ["copyDeclarative", "syncEmpty"], gen
        assert [Path(p).resolve() for p in gen["copyDeclarative"]["from"]] == [(root / "app/patches/a.json").resolve()], gen
        assert gen["copyDeclarative"]["include"] == ["*.json"], gen
        assert gen["copyDeclarative"]["exclude"] == ["*.tmp"], gen
        assert gen["syncEmpty"]["from"] == [], gen
        work = app["extraWork"]
        for allowed in ("copyDeclarative", "syncEmpty"):
            assert not any(allowed in w for w in work), (allowed, work)
        for blocked in ("copyOnlyIf", "copyReleaseOnly", "copyDebugOnly", "copyFiltered", "copyClosureInclude", "copyDoLast", "copyChained", "copyFromBuild", "copyImperative"):
            assert any(blocked in w for w in work), (blocked, work)
    print("Gradle model.init.gradle declarative Copy inspection check passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle", type=Path, help="Optional path to gradle executable for importer check")
    args = parser.parse_args()
    check_engine()
    if args.gradle:
        check_gradle_import(args.gradle)
