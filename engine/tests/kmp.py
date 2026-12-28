#!/usr/bin/env python3
"""KMP resolution, consumers, test runners, clean parity and live Gradle import."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile

TANDOOR = os.environ.get("TANDOOR") or shutil.which("tandoor") or str(Path(__file__).resolve().parents[1] / "target/release/tandoor")
VERSION = "2.4.21"
APPLE_NATIVE = sys.platform == "darwin" and (
    os.environ.get("TANDOOR_KONAN_HOME")
    or (Path.home() / f".konan/kotlin-native-prebuilt-macos-aarch64-{VERSION}/bin/konanc").is_file()
)


def write(root, name, text):
    file = root / name
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text)
    return file


def tandoor(root, *args, ok=True):
    proc = subprocess.run([TANDOOR, *args, "--json"], cwd=root, text=True, capture_output=True)
    assert (proc.returncode == 0) == ok, (args, proc.stdout, proc.stderr)
    data = json.loads(proc.stdout)
    assert data["ok"] == ok, data
    return data


def fixture(root):
    write(root, "tandoor.xdl", f'project {{ name "multi", tools {{ kotlin "{VERSION}" }} }}')
    for mod in ("core", "feature"):
        common = ('"org.jetbrains.kotlinx:kotlinx-serialization-json:1.9.0", '
                  '"org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2"'
                  if mod == "core" else ':projects.core')
        framework = 'framework { baseName "Shared", isStatic true }' if mod == "feature" else ""
        write(root, f"{mod}/tandoor.xdl", f'''kmpLibrary {{
  jvm {{ java 17 }}
  android {{ namespace "example.{mod}", compileSdk 36, minSdk 24 }}
  macosArm64 {{}}
  iosSimulatorArm64 {{ {framework} }}
  serialization {{}}
  commonMain {{ api [{common}] }}
  commonTest {{ implementation ["org.jetbrains.kotlin:kotlin-test"] }}
}}''')
    source = write(root, "core/src/commonMain/kotlin/Core.kt", '''package example
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.coroutines.Job
@Serializable data class Result(val text: String)
expect fun platform(): String
private fun suffix() = "!"
fun greeting() = platform() + suffix()
fun encoded() = Json.encodeToString(Result(Job().isActive.toString()))
''')
    for name in ("android", "jvm", "macosArm64", "iosSimulatorArm64"):
        write(root, f"core/src/{name}Main/kotlin/Platform.kt",
              f'package example\nactual fun platform() = "{name}"\n')
    write(root, "core/src/nativeMain/kotlin/Native.kt", 'package example\nexpect fun os(): String')
    write(root, "core/src/appleMain/kotlin/Apple.kt", 'package example\nactual fun os() = "Apple"')
    write(root, "core/src/iosMain/kotlin/Ios.kt", 'package example\nfun mobile() = os()')
    write(root, "core/src/androidMain/res/values/strings.xml",
          '<resources><string name="shared_name">Shared</string></resources>')
    write(root, "core/src/androidMain/AndroidManifest.xml",
          '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><uses-permission android:name="android.permission.INTERNET"/></manifest>')
    write(root, "feature/src/commonMain/kotlin/Feature.kt",
          'package example\nclass Feature { fun text() = greeting() + encoded() }\n')
    write(root, "feature/src/commonTest/kotlin/SharedTest.kt", '''package example
import kotlin.test.*
class SharedTest { @Test fun common() { assertTrue(Feature().text().contains("true")) } }
''')
    for target, name in [("android","androidUnitTest"), ("jvm","jvmTest"), ("macosArm64","macosArm64Test")]:
        write(root, f"feature/src/{name}/kotlin/TargetTest.kt", f'''package example
import kotlin.test.*
class TargetTest {{ @Test fun actualTarget() {{ assertEquals("{target}", platform()) }} }}
''')
    write(root, "desktop/tandoor.xdl", 'jvmLibrary { dependencies { implementation [:projects.feature] } }')
    write(root, "app/tandoor.xdl", '''androidApplication {
  namespace "example.app"
  compileSdk 36
  minSdk 24
  targetSdk 36
  applicationId "example.app"
  dependencies { implementation [:projects.feature] }
}''')
    write(root, "app/src/main/AndroidManifest.xml", '<manifest><application/></manifest>')
    for mod in ("app", "desktop"):
        write(root, f"{mod}/src/main/kotlin/Use.kt", 'package consumer\nfun use() = example.Feature().text()')
    return source


def parity(root, src):
    targets = [(":app", "apk", []), (":desktop", "jar", []), (":core", "jar", ["--target", "jvm"])]
    if APPLE_NATIVE:
        targets.extend([(":feature", "klib", ["--target", "macosArm64"]),
                        (":core", "klib", ["--target", "macosArm64"])])

    def artifacts(offline=True):
        outputs = []
        extra = ["--offline", "--locked"] if offline else ["--locked"]
        for module, kind, args in targets:
            result = tandoor(root, "build", module, *args, *extra)
            outputs.append(hashlib.sha256(Path(result[kind]).read_bytes()).hexdigest())
        return outputs

    baseline = artifacts(offline=False)
    if APPLE_NATIVE:
        assert tandoor(root, "build", ":feature", "--target", "macosArm64",
                    "--locked", "--offline")["steps"] == []
    original = src.read_text()
    actual_names = ("android", "jvm", "macosArm64") if APPLE_NATIVE else ("android", "jvm")
    actual = [root / f"core/src/{name}Main/kotlin/Platform.kt" for name in actual_names]
    before = [p.read_text() for p in actual]
    for change in ("private", "api", "actual", "undo"):
        if change == "private":
            src.write_text(original.replace('"!"', '"!!"'))
        elif change == "api":
            src.write_text(src.read_text() + '\nfun added(): Int = 42\n')
        elif change == "actual":
            for file, text in zip(actual, before):
                file.write_text(text.rstrip() + ' + " changed"\n')
        else:
            src.write_text(original)
            for file, text in zip(actual, before):
                file.write_text(text)
        incremental = artifacts()
        if change == "undo":
            assert incremental == baseline, (change, incremental, baseline)
        else:
            assert incremental != baseline, change
        # Disable both whole-result restores and the previous build's state.
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")
        clean = artifacts()
        assert incremental == clean, (change, incremental, clean)
        print("  byte parity for", change)


def builds(root):
    src = fixture(root)
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    lock = (root / "tandoor.lock").read_text()
    for name in ("macosArm64", "iosSimulatorArm64"):
        assert f"[klib :core {name}]" in lock and f"[klib :feature@test {name}]" in lock
        for lib in ("kotlinx-coroutines-core", "kotlinx-serialization-json"):
            entry = next(line for line in lock.splitlines()
                         if line.startswith(f"library org.jetbrains.kotlinx:{lib}-{name.lower()}:"))
            assert ".klib " in entry and len(entry.split()[3]) == 64, entry
    for target in ("jvm", "android"):
        result = tandoor(root, "test", ":feature", "--target", target, "--locked")
        assert result["passed"] == 2 and result["failed"] == 0, result
        print("  common and platform tests passed on", target)
    aar = tandoor(root, "build", ":core", "--target", "android", "--locked")
    with ZipFile(aar["aar"]) as z:
        assert b"android.permission.INTERNET" in z.read("AndroidManifest.xml")
        assert any(name.startswith("res/values/") for name in z.namelist())
    paired = ["build", ":feature", "--target", "jvm", "--target", "android", "--locked"]
    for bad in [("--target", "android"), ("--target", "missing"), ("--klib",), ("--framework",)]:
        tandoor(root, *paired, *bad, ok=False)
    tandoor(root, "test", ":feature", "--target", "jvm", "--target", "android", ok=False)
    tandoor(root, "build", ":feature", "--target", "iosSimulatorArm64", "--klib", "--framework", ok=False)
    result = tandoor(root, *paired)
    assert {a["kind"] for a in result["artifacts"]} == {"jar", "aar"}, result
    assert not tandoor(root, *paired, "--offline")["steps"]
    reverse = tandoor(root, "build", ":feature", "--target", "android", "--target", "jvm", "--locked", "--offline")
    assert not reverse["steps"] and {a["file"] for a in reverse["artifacts"]} == {a["file"] for a in result["artifacts"]}
    parity(root, src)
    if APPLE_NATIVE:
        native = tandoor(root, "test", ":feature", "--target", "macosArm64", "--locked")
        assert native["passed"] == 2 and native["failed"] == 0, native
        print("  macOS tests passed")
        combined = [*paired, "--target", "iosSimulatorArm64", "--klib"]
        products = tandoor(root, *combined)
        assert {a["kind"] for a in products["artifacts"]} == {"klib", "jar", "aar"}, products
        assert not list((root / ".tandoor/iosSimulatorArm64").rglob("*.framework"))
        assert not tandoor(root, *combined, "--offline")["steps"]
        native_only = tandoor(root, "build", ":feature", "--target", "iosSimulatorArm64",
                           "--target", "macosArm64", "--klib", "--offline", "--locked")
        assert {(a["target"], a["kind"]) for a in native_only["artifacts"]} == {
            ("iosSimulatorArm64", "klib"), ("macosArm64", "klib")}
        assert not native_only["steps"], native_only
        framework_check(root)
    else:
        print("  skipped Apple Kotlin/Native execution (host has no macOS Kotlin/Native 2.4.21)")


def framework_check(root):
    result = tandoor(root, "build", ":feature", "--target", "iosSimulatorArm64", "--framework",
                  "--locked")
    framework = Path(result["framework"])
    header = (framework / "Headers/Shared.h").read_text()
    assert "@interface SharedFeature" in header
    mach = subprocess.check_output(["otool", "-hv", framework / "Shared"], text=True)
    assert "MH_MAGIC_64" in mach and "ARM64" in mach, mach
    print("  iOS simulator Mach-O object and Objective-C header verified")
    link = ["build", ":feature", "--target", "iosSimulatorArm64", "--locked", "--offline"]
    assert not tandoor(root, *link)["steps"]
    properties = write(root, "gradle.properties", "kotlin.native.binary.gc=cms\nkotlin.native.binary.smallBinary=true\n")
    assert not tandoor(root, *link, "--klib")["steps"]
    relinked = tandoor(root, *link)
    assert [s["step"] for s in relinked["steps"]] == [":feature iosSimulatorArm64 framework"], relinked
    assert not tandoor(root, *link)["steps"]
    properties.write_text("kotlin.native.binary.smallBinary=invalid\n")
    assert "kotlin.native.binary.smallBinary" in str(tandoor(root, *link, ok=False))
    print("  native binary options invalidated the link only")


def live(root):
    gradle = os.environ.get("GRADLE")
    if not gradle:
        gradle = next(Path.home().glob(".gradle/wrapper/dists/gradle-9.9.4-bin/*/gradle-9.9.4/bin/gradle"), None) or shutil.which("gradle")
    if not gradle:
        raise RuntimeError("Install Gradle 9.9.4 or set GRADLE")
    wrapper = write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n')
    wrapper.chmod(0o755)
    write(root, "settings.gradle", """pluginManagement { repositories { mavenCentral(); google(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { mavenCentral(); google() } }
rootProject.name = 'live'
include ':shared', ':app'
""")
    write(root, "build.gradle", """plugins {
 id 'org.jetbrains.kotlin.multiplatform' version '2.4.21' apply false
 id 'com.android.kotlin.multiplatform.library' version '9.3.3' apply false
 id 'com.android.application' version '9.3.3' apply false
}
""")
    write(root, "shared/build.gradle", """plugins {
 id 'org.jetbrains.kotlin.multiplatform'
 id 'com.android.kotlin.multiplatform.library'
}
kotlin {
 jvm()
 android { namespace = 'sample.shared'; compileSdk = 36; minSdk = 24 }
 macosArm64()
 iosSimulatorArm64 { binaries.framework { baseName = 'Live'; isStatic = true } }
 sourceSets { commonMain { dependencies { implementation 'org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2' } } }
}
""")
    write(root, "shared/src/commonMain/kotlin/Api.kt",
          'package sample\nexpect fun target(): String\nfun answer() = kotlinx.coroutines.Job().isActive')
    for name in ("android", "jvm", "macosArm64", "iosSimulatorArm64"):
        write(root, f"shared/src/{name}Main/kotlin/Platform.kt", f'package sample\nactual fun target() = "{name}"')
    write(root, "app/build.gradle", """plugins { id 'com.android.application' }
android { namespace 'sample.app'; compileSdk 36; defaultConfig { applicationId 'sample.app'; versionCode 1; versionName '1.0'; minSdk 24; targetSdk 36 } }
dependencies { implementation project(':shared') }
""")
    write(root, "app/src/main/AndroidManifest.xml", '<manifest><application/></manifest>')
    write(root, "app/src/main/kotlin/Use.kt", 'package sample.app\nfun platform() = sample.target()')
    sdk = Path(os.environ.get("ANDROID_HOME", Path.home() / "Library/Android/sdk"))
    minor = (sdk / "platforms/android-37.2/android.jar").is_file()
    if minor:
        shared = root / "shared/build.gradle"
        shared.write_text(shared.read_text().replace("compileSdk = 36", "compileSdk { version = release(37) { minorApiLevel = 2 } }"))
    result = tandoor(root, "import")
    assert not result["gaps"], result
    config = (root / "shared/tandoor.xdl").read_text()
    assert "kmpLibrary" in config and "androidResources false" in config, config
    model = json.loads((root / ".tandoor/gradle.json").read_text())
    assert model["gradle"] == "9.9.4"
    lock = (root / "tandoor.lock").read_text()
    assert "com.android.tools.build:aapt2:9.3.3-15703166" in lock
    assert "com.android.tools.build:manifest-merger:32.3.3" in lock
    if minor:
        xdl = root / "shared/tandoor.xdl"
        original = xdl.read_text()
        assert "compileSdkMinor 2" in original, original
        xdl.write_text(original.replace("compileSdkMinor 2", "compileSdkMinor 99"))
        failed = tandoor(root, "build", ":app", "--locked", ok=False)
        assert "no platform 37.99" in str(failed), failed
        xdl.write_text(original)
    tandoor(root, "build", ":app", "--locked")
    assert tandoor(root, "build", ":app", "--locked", "--offline")["steps"] == []
    with ZipFile(root / ".tandoor/debug/app/R-all.jar") as classes:
        assert "sample/shared/R.class" not in classes.namelist()
    config_path = root / "shared/tandoor.xdl"
    config_path.write_text(config.replace("androidResources false", "androidResources true"))
    tandoor(root, "build", ":app", "--locked", "--offline")
    with ZipFile(root / ".tandoor/debug/app/R-all.jar") as classes:
        assert "sample/shared/R.class" in classes.namelist()
    config_path.write_text(config)
    tandoor(root, "build", ":app", "--locked", "--offline")
    with ZipFile(root / ".tandoor/debug/app/R-all.jar") as classes:
        assert "sample/shared/R.class" not in classes.namelist()
    print("  Gradle 9.9.4 import matched and imported Android application built")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-kmp-") as tmp:
        for name, run in [("builds", builds), ("gradle", live)]:
            project = Path(tmp).resolve() / name
            try:
                run(project)
            finally:
                if project.exists():
                    subprocess.run([TANDOOR, "stop"], cwd=project)
    print("KMP checks passed")
