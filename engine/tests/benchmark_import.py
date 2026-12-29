"""Check baseline profile plugin build types against live AGP and native imports."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import xml.etree.ElementTree as ET
import zipfile
from tempfile import TemporaryDirectory


def producer(root):
    with (root / "settings.gradle").open("a") as settings:
        settings.write("include ':producer'\n")
    with (root / "app/build.gradle").open("a") as app:
        app.write("dependencies { baselineProfile project(':producer') }\n")
    main = root / "app/src/main"
    (main / "kotlin").mkdir()
    (main / "kotlin/Main.kt").write_text("package example.benchmark\nclass Main : android.app.Activity()\n")
    (main / "AndroidManifest.xml").write_text("""<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <application>
        <activity android:name=".Main" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN"/>
                <category android:name="android.intent.category.LAUNCHER"/>
            </intent-filter>
        </activity>
    </application>
</manifest>""")
    module = root / "producer"
    source = module / "src/main/kotlin"
    source.mkdir(parents=True)
    (module / "build.gradle").write_text("""apply plugin: 'com.android.test'
apply plugin: 'androidx.baselineprofile'
android {
    namespace 'example.producer'
    compileSdk 36
    targetProjectPath = ':app'
    defaultConfig {
        minSdk 24
        targetSdk 36
        testInstrumentationRunner 'androidx.test.runner.AndroidJUnitRunner'
        testInstrumentationRunnerArguments targetAppId: 'example.benchmark', 'androidx.benchmark.suppressErrors': 'EMULATOR,LOW-BATTERY'
    }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
}
baselineProfile { useConnectedDevices = true }
dependencies {
    implementation 'androidx.benchmark:benchmark-macro-junit4:1.6.0-alpha03'
    implementation 'androidx.test:runner:1.7.0'
}
""")
    (source.parent / "AndroidManifest.xml").write_text("<manifest/>")
    (source / "ProfileTest.kt").write_text("""package example.producer
import androidx.benchmark.macro.junit4.BaselineProfileRule
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Rule
import org.junit.Test

class ProfileTest {
    @get:Rule val rule = BaselineProfileRule()
    @Test fun startup() {
        val app = InstrumentationRegistry.getArguments().getString("targetAppId")!!
        rule.collect(packageName = app, includeInStartupProfile = true) { startActivityAndWait() }
    }
}
""")


def project(root):
    (root / "settings.gradle").write_text("""dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = 'benchmark-import'
include ':app', ':lib', ':shared', ':core'
""")
    (root / "gradle.properties").write_text("org.gradle.workers.max=2\nandroid.useAndroidX=true\n")
    (root / "build.gradle").write_text("""buildscript {
    repositories { google(); mavenCentral(); gradlePluginPortal() }
    dependencies {
        classpath 'com.android.tools.build:gradle:9.6.0-alpha08'
        classpath 'org.jetbrains.kotlin:kotlin-gradle-plugin:2.5.0'
        classpath 'androidx.benchmark:benchmark-baseline-profile-gradle-plugin:1.6.0-alpha03'
    }
}
""")
    for module in ("app", "lib"):
        folder = root / module / "src/main"
        folder.mkdir(parents=True)
        (folder / "AndroidManifest.xml").write_text('<manifest><application/></manifest>')
    (root / "lib/build.gradle").write_text("""apply plugin: 'com.android.library'
android {
    namespace 'example.lib'
    compileSdk 36
    defaultConfig { minSdk 24 }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
}
""")
    for name in ("shared", "core"):
        (root / name).mkdir()
        dependency = "implementation project(':core')" if name == "shared" else ""
        (root / name / "build.gradle").write_text(f"""apply plugin: 'org.jetbrains.kotlin.multiplatform'
apply plugin: 'com.android.kotlin.multiplatform.library'
kotlin {{
    android {{ namespace = 'example.{name}'; compileSdk = 36; minSdk = 24 }}
    jvm('desktop')
    sourceSets {{ commonMain {{ dependencies {{ {dependency} }} }} }}
}}
""")
    app = root / "app"
    (app / "build.gradle").write_text("""apply plugin: 'com.android.application'
apply plugin: 'androidx.baselineprofile'
android {
    namespace 'example.benchmark'
    compileSdk 36
    defaultConfig { applicationId 'example.benchmark'; minSdk 24; targetSdk 36; versionCode 1; versionName '1' }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
    buildTypes.release { minifyEnabled true; shrinkResources true }
}
dependencies { implementation project(':lib'); implementation project(':shared') }
""")
    profiles = app / "src/release/generated/baselineProfiles"
    profiles.mkdir(parents=True)
    (profiles / "baseline-prof.txt").write_text("Lexample/benchmark/Main;\n")


def check(root, variant, prime):
    project(root)
    if variant == "nonMinifiedRelease":
        producer(root)
    binary = os.environ.get("TANDOOR") or shutil.which("tandoor") or str(Path(__file__).resolve().parents[1] / "target/release/tandoor")
    env = dict(os.environ, TANDOOR_STRICT_IMPORT="1", TANDOOR_CACHE="off")
    env.pop("TANDOOR_OUT", None)
    if "GRADLE" in env:
        env["PATH"] = str(Path(env["GRADLE"]).parent) + os.pathsep + env["PATH"]

    def run(*args, ok=True):
        compare = args[0] in ("import", "check")
        offline = [] if prime and args[0] != "check" and "--locked" not in args else ["--offline"]
        scope = ["--android-only"] if compare else []
        proc = subprocess.run([binary, *args, "--once", *offline, *scope, "--variant", variant, "--json"],
                              cwd=root, text=True, capture_output=True, env=env, timeout=300)
        assert (proc.returncode == 0) == ok, (args, proc.stdout, proc.stderr)
        report = json.loads(proc.stdout)
        assert report["ok"] == ok, report
        if ok and compare:
            assert report["gaps"] == [] and report["order"] == [], report
        return report

    run("import")
    lock = (root / "tandoor.lock").read_bytes()
    run("check", "--gradle")
    run("check", "--model", ".tandoor/gradle.json")
    assert (root / "tandoor.lock").read_bytes() == lock
    model = json.loads((root / ".tandoor/gradle.json").read_text())
    modules = {m["path"]: m for m in model["modules"]}
    # A default Android artifact view drops the local dependency before
    # the AAR has been built. The Android class JAR view must rank it.
    for cp in ("compile", "runtime"):
        entries = modules[":shared"]["kmp"]["targets"]["android"][cp]
        core = next(row for row in entries if row.get("module") == ":core")
        assert isinstance(core["rank"], int), core
    module = modules[":app"]
    assert modules[":lib"]["variant"] == ("debug" if variant == "debug" else "release")
    app = root / "app"
    xdl = (app / "tandoor.xdl").read_text()
    build = next(b for b in module["android"]["buildTypes"] if b["name"] == variant)
    effective = module["effective"]
    assert module["variant"] == effective["buildType"] == variant
    if variant in ("debug", "release"):
        assert "profileable" not in xdl and "baselineProfiles" not in xdl
        print(f"Verified ordinary {variant} import and check")
        return
    optimized = variant == "benchmarkRelease"
    assert build["profileable"] is effective["profileable"] is True
    assert effective["testOnly"] is False
    assert build["debuggable"] is False
    assert build["shrink"] is build["minify"] is effective["minify"] is optimized
    assert build["fallbacks"] == ["release"] and build["signing"] == "debug"
    assert effective["signing"]["alias"].lower() == "androiddebugkey"
    assert effective["manifestOverlays"] == [str(app / "src/release/AndroidManifest.xml")]
    profile_dirs = [app / "src/main/baselineProfiles", app / f"src/{variant}/baselineProfiles"]
    if optimized:
        profile_dirs.append(app / "src/release/generated/baselineProfiles")
    assert effective["profileDirectories"] == [str(p) for p in profile_dirs]
    assert str(app / "src/release/res") in module["android"]["sourceSets"][variant]["res"]
    assert "profileable true" in xdl and ("src/release/generated/baselineProfiles" in xdl) == optimized
    # A copied release manifest only matters when it exists.
    (app / "src/release/AndroidManifest.xml").write_text("<manifest/>")
    assert "manifest" in str(run("check", "--gradle", ok=False))
    if not optimized:
        (app / "src/release/AndroidManifest.xml").unlink()
        check_producer(root, modules[":producer"], variant, run)
    print(f"Verified {variant} with the AGP manifest and profile tasks")


def check_producer(root, module, variant, run):
    effective = module["effective"]
    assert module["variant"] == variant
    build = next(b for b in module["android"]["buildTypes"] if b["name"] == variant)
    assert build["debuggable"] is True and build["minify"] is False and build["signing"] == "debug"
    assert module["android"]["selfInstrumenting"] is True
    assert effective["applicationId"] == "example.producer"
    xdl = (root / "producer/tandoor.xdl").read_text()
    assert "selfInstrumenting true" in xdl and "app :projects.app" in xdl
    assert 'targetAppId: "example.benchmark"' in xdl
    assert '"androidx.benchmark.suppressErrors": "EMULATOR,LOW-BATTERY"' in xdl
    tools = Path(os.environ.get("ANDROID_HOME") or os.environ["ANDROID_SDK_ROOT"]) / "build-tools/36.0.0"
    android = "{http://schemas.android.com/apk/res/android}"

    def assemble(*flags):
        report = run("device-test", ":producer", "--assemble-only", *flags)
        digests = {}
        for key, identity in (("apk", "example.benchmark"), ("testApk", "example.producer")):
            apk = Path(report[key])
            subprocess.run([tools / "apksigner", "verify", apk], check=True)
            badging = subprocess.check_output([tools / "aapt2", "dump", "badging", apk], text=True)
            assert f"package: name='{identity}'" in badging
            with zipfile.ZipFile(apk) as archive:
                descriptor = b"Lexample/producer/ProfileTest;" if key == "testApk" else b"Lexample/benchmark/Main;"
                assert any(descriptor in archive.read(name) for name in archive.namelist() if name.endswith(".dex"))
            manifest = ET.parse(apk.parent / "AndroidManifest.xml")
            assert manifest.getroot().get("package") == identity
            if key == "testApk":
                runner = manifest.find("instrumentation")
                assert runner.get(android + "targetPackage") == identity
                assert runner.get(android + "name") == "androidx.test.runner.AndroidJUnitRunner"
            else:
                assert manifest.find("application").get(android + "debuggable") != "true"
                assert manifest.find("application/profileable").get(android + "shell") == "true"
            digests[key] = hashlib.sha256(apk.read_bytes()).digest()
        return digests

    original = assemble()
    shutil.rmtree(root / ".tandoor")
    rebuilt = assemble("--locked")
    assert rebuilt == original, "clean producer or target APK differed"
    print("Verified signed target and self-instrumenting producer APKs against a clean offline build")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prime", action="store_true", help="Allow downloads on import and initial assembly. Checks and clean rebuilds run offline.")
    args = parser.parse_args()
    for name in ("benchmarkRelease", "nonMinifiedRelease", "debug", "release"):
        with TemporaryDirectory() as folder:
            check(Path(folder).resolve(), name, args.prime)
