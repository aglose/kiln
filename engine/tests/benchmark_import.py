"""Check baseline profile plugin build types against live AGP and native imports."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory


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
    binary = os.environ.get("TANDOOR") or shutil.which("tandoor") or str(Path(__file__).resolve().parents[1] / "target/release/tandoor")
    env = dict(os.environ, TANDOOR_STRICT_IMPORT="1")
    if "GRADLE" in env:
        env["PATH"] = str(Path(env["GRADLE"]).parent) + os.pathsep + env["PATH"]

    def run(*args, ok=True):
        offline = [] if prime and args == ("import",) else ["--offline"]
        proc = subprocess.run([binary, *args, "--once", *offline, "--android-only", "--variant", variant, "--json"],
                              cwd=root, text=True, capture_output=True, env=env, timeout=180)
        assert (proc.returncode == 0) == ok, (args, proc.stdout, proc.stderr)
        report = json.loads(proc.stdout)
        assert report["ok"] == ok, report
        if ok:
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
    print(f"Verified {variant} with the AGP manifest and profile tasks")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prime", action="store_true", help="Allow dependency downloads on import. Checks always run offline.")
    args = parser.parse_args()
    for name in ("benchmarkRelease", "nonMinifiedRelease", "debug", "release"):
        with TemporaryDirectory() as folder:
            check(Path(folder).resolve(), name, args.prime)
