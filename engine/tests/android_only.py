#!/usr/bin/env python3
"""Exercise strict Android-only import and saved-model checks with real Gradle."""
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
from unittest.mock import patch

from kmp import TANDOOR, VERSION, tandoor, write


def check_runtime(root, message, model, scoped):
    helper = next(m for m in model["modules"] if m["path"] == ":helper")
    reference = (root / "helper/runtime.sha256").read_text().splitlines()
    assert helper["jvmApplication"] is True
    assert [f["sha256"] for f in helper["runtimeFiles"]] == reference
    names = [f["file"] for f in helper["runtimeFiles"]]
    assert "commons-codec-1.17.1.jar" in names, names
    assert not any(n.startswith(("gson-", "kotlin-test-", "junit-")) for n in names), names
    flags = ("build", ":helper", "--runtime-classpath", "--locked", "--once")

    def build(*args):
        result = tandoor(root, *flags, *args)
        paths = [Path(p) for p in result["runtimeClasspath"]]
        assert all(p.is_absolute() and p.is_file() for p in paths), paths
        assert paths[0] == Path(result["jar"]), result
        assert [sha256(p.read_bytes()).hexdigest() for p in paths[1:]] == reference, paths
        output = subprocess.check_output(
            [Path(os.environ["JAVA_HOME"]) / "bin/java", "-cp", os.pathsep.join(map(str, paths)),
             "sample.MainKt"], cwd=root, text=True, timeout=30)
        assert output.strip() == sha256(message.read_bytes()).hexdigest(), output
        return paths[0].read_bytes()

    lock = root / "tandoor.lock"
    original = lock.read_text()
    baseline = build()
    message.write_text("edited runtime resource")
    edited = build("--offline")
    assert edited != baseline
    with patch.dict(os.environ, TANDOOR_OUT=str(root / "clean"), TANDOOR_CACHE="off"):
        assert build("--offline") == edited
    assert lock.read_text() == original

    # A valid list of the same JARs in a different order is unsafe to launch.
    section = next(s for s in original.split("\n\n") if s.startswith("[runtime :helper]"))
    header, *entries = section.splitlines()
    reordered = "\n".join([header, *reversed(entries)])
    assert reordered != section.rstrip()
    lock.write_text(original.replace(section.rstrip(), reordered))
    refused = tandoor(root, *flags, "--offline", ok=False)
    assert "runtime" in str(refused).lower(), refused
    lock.write_text(original)

    for key in ("runtime", "runtimeFiles"):
        saved = helper.pop(key)
        drift = write(root, "drift.json", json.dumps(model))
        refusal = tandoor(root, "check", *scoped, "--model", str(drift), "--offline", ok=False)
        assert ":helper" in str(refusal) and "runtime" in str(refusal).lower(), refusal
        helper[key] = saved

    # A relock keeps the import, but not what Gradle confirmed about the application.
    subprocess.run([TANDOOR, "lock", "--offline"], cwd=root, check=True, timeout=120)
    assert "[import]\n" in lock.read_text() and "[import scope]\nandroid\n" in lock.read_text()
    refused = tandoor(root, *flags, "--offline", ok=False)
    assert "tandoor import" in str(refused), refused

    # A project that owns its lock has no import to be current with. Its class
    # path still has to be the one of Gradle's run task.
    owned = [s for s in lock.read_text().split("\n\n") if not s.startswith(("[import]", "[included builds]"))]
    lock.write_text("\n\n".join(owned))
    subprocess.run([TANDOOR, "lock", "--offline"], cwd=root, check=True, timeout=120)
    text = lock.read_text()
    assert "[import]" not in text and "[import scope]\nandroid\n" in text
    assert build("--offline") == edited
    script = root / "helper/tandoor.xdl"
    declared = script.read_text()
    script.write_text(declared.replace("commons-codec:1.17.1", "commons-codec:1.17.0"))
    assert script.read_text() != declared
    refused = tandoor(root, *flags, "--offline", ok=False)
    assert "does not fit the build files" in str(refused), refused
    script.write_text(declared)
    lock.write_text(original)


def check_tandoor_only_application(root, scoped):
    """The application leaves Gradle, and the modules it shares with other builds stay."""
    settings, shared = root / "settings.gradle", root / "shared/build.gradle"
    original, config = settings.read_text(), shared.read_text()
    lock = (root / "tandoor.lock").read_bytes()
    live = ("check", "--gradle", "--offline", *scoped)
    only = ("--tandoor-only", ":app")

    listed = tandoor(root, *live, *only, ok=False)
    assert "Gradle has this module too" in str(listed), listed

    settings.write_text(original.replace("':app', ", ""))
    assert settings.read_text() != original
    unlisted = tandoor(root, *live, ok=False)
    assert ":app: module is missing from the Gradle model" in str(unlisted), unlisted
    assert "pass --tandoor-only :app" in str(unlisted), unlisted
    result = tandoor(root, *live, *only)
    assert result["variant"] == "debug" and result["tandoorOnly"] == [":app"], result
    assert result["gaps"] == result["order"] == [], result

    shared.write_text(config.replace("coroutines-core:1.10.2", "coroutines-core:1.11.0")
                      .replace("minSdk = 24", "minSdk = 26"))
    drift = tandoor(root, *live, *only, ok=False)
    assert "kotlinx-coroutines-core" in str(drift) and "namespace or SDK differs" in str(drift), drift
    shared.write_text(config)

    settings.write_text(original.replace("':app', ", "").replace("include ':shared', ", "include "))
    vanished = tandoor(root, *live, *only, ok=False)
    assert "no Android targets" in str(vanished), vanished
    settings.write_text(original)
    assert (root / "tandoor.lock").read_bytes() == lock


def check_kotlin_arguments(root, scoped):
    """Arguments of the shared module are compared, and import writes what all its compilations have."""
    script, config = root / "shared/build.gradle", root / "shared/tandoor.xdl"
    original, declared = script.read_text(), config.read_text()
    live = ("check", "--gradle", "--offline", *scoped)

    def differs(text):
        script.write_text(text)
        errors = tandoor(root, *live, ok=False)["gaps"]
        script.write_text(original)
        return [e for e in errors if "Kotlin compiler arguments" in e]

    where = ":shared: the Kotlin compiler arguments of android (main, deviceTest) differ: "
    common = original.replace("kotlin {\n", "kotlin {\n    compilerOptions { freeCompilerArgs.add('-Xcontext-parameters') }\n")
    found = differs(common)
    assert found == [where + "only Gradle has -Xcontext-parameters"], found
    android = original.replace("    android {\n", """    android {
        compilerOptions {
            freeCompilerArgs.add('-Xno-param-assertions'); optIn.add('kotlin.ExperimentalStdlibApi'); progressiveMode = true
        }
""")
    found = differs(android)
    assert found == [where + "only Gradle has -Xno-param-assertions -opt-in=kotlin.ExperimentalStdlibApi -progressive"], found

    # Import writes them, and the engine compiles with them.
    fresh = root.parent / f"{root.name}-arguments"
    try:
        shutil.copytree(root, fresh, ignore=shutil.ignore_patterns(".tandoor", ".gradle", "build", "tandoor.*", "gradle.json", "drift.json"))
        (fresh / "shared/build.gradle").write_text(android)
        assert tandoor(fresh, "import", *scoped, "--offline")["gaps"] == []
        text = (fresh / "shared/tandoor.xdl").read_text()
        assert all(a in text for a in ("-Xno-param-assertions", "kotlin.ExperimentalStdlibApi", "-progressive")), text
        tandoor(fresh, "build", ":shared", "--variant", "debug", "--locked", "--offline", "--once")
        # Nothing in a build file says it for one compilation alone.
        (fresh / "shared/tandoor.xdl").write_text(declared)
        (fresh / "shared/build.gradle").write_text(
            original + "\ntasks.named('compileAndroidMain') { compilerOptions.freeCompilerArgs.add('-Xno-call-assertions') }\n")
        refused = tandoor(fresh, "import", *scoped, "--offline", ok=False)
        assert "arguments of android (main) differ: only Gradle has -Xno-call-assertions" in str(refused), refused
    finally:
        shutil.rmtree(fresh, ignore_errors=True)


def check(root):
    gradle = os.environ.get("GRADLE") or next(
        Path.home().glob(".gradle/wrapper/dists/gradle-9.9.4-bin/*/gradle-9.9.4/bin/gradle"), None)
    assert gradle, "Set GRADLE to the Gradle 9.9.4 executable"
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@" :helper:runtimeReport\n').chmod(0o755)
    write(root, "settings.gradle", """pluginManagement { repositories { mavenCentral(); google(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { mavenCentral(); google() } }
rootProject.name = 'android-scope'
include ':shared', ':app', ':desktop', ':helper'
""")
    write(root, "build.gradle", """plugins {
    id 'org.jetbrains.kotlin.multiplatform' version 'VERSION' apply false
    id 'org.jetbrains.kotlin.jvm' version 'VERSION' apply false
    id 'com.android.kotlin.multiplatform.library' version '9.3.3' apply false
    id 'com.android.application' version '9.3.3' apply false
}
""".replace("VERSION", VERSION))
    write(root, "app/build.gradle", """plugins { id 'com.android.application' }
android {
    namespace 'sample.app'
    compileSdk 36
    defaultConfig { applicationId 'sample.app'; versionCode 1; versionName '1.0'; minSdk 24; targetSdk 36 }
}
dependencies { implementation project(':shared') }
""")
    write(root, "app/src/main/AndroidManifest.xml", '<manifest><application/></manifest>')
    # Gradle chooses two variants of kotlin-test. The second contributes
    # kotlin-test-junit even though the primary artifact was already visited.
    write(root, "helper/build.gradle", """import java.security.MessageDigest
plugins { id 'org.jetbrains.kotlin.jvm'; id 'application' }
application { mainClass = 'sample.MainKt' }
dependencies {
    compileOnly 'com.google.code.gson:gson:2.10.1'
    runtimeOnly 'commons-codec:commons-codec:1.17.1'
    testImplementation 'org.jetbrains.kotlin:kotlin-test:VERSION'
}
test { useJUnit() }
// Compute an independent reference from the class path used by JavaExec.
tasks.register('runtimeReport') {
    doLast {
        def jars = tasks.run.classpath.files - sourceSets.main.output.files
        file('runtime.sha256').text = jars.collect {
            MessageDigest.getInstance('SHA-256').digest(it.bytes).encodeHex()
        }.join('\\n')
    }
}
""".replace("VERSION", VERSION))
    write(root, "helper/src/main/kotlin/Compile.kt", """package sample
fun compileOnlyType(value: com.google.gson.Gson) = value.toString()
""")
    write(root, "helper/src/main/kotlin/Main.kt", """package sample
fun main() {
    val codec = Class.forName("org.apache.commons.codec.digest.DigestUtils")
    val text = checkNotNull(codec.classLoader.getResource("sample/message.txt")).readText()
    println(codec.getMethod("sha256Hex", String::class.java).invoke(null, text))
}
""")
    message = write(root, "helper/src/main/resources/sample/message.txt", "runtime ready")
    write(root, "helper/src/test/kotlin/HelperTest.kt", "import kotlin.test.Test\nclass HelperTest { @Test fun ok() {} }")
    desktop = write(root, "desktop/build.gradle", """plugins { id 'org.jetbrains.kotlin.multiplatform' }
kotlin { jvm("desktop") }
""")
    write(root, "shared/build.gradle", """plugins {
    id 'org.jetbrains.kotlin.multiplatform'
    id 'com.android.kotlin.multiplatform.library'
}
kotlin {
    jvm("desktop")
    android {
        namespace = 'sample.shared'; compileSdk = 36; minSdk = 24
        withDeviceTestBuilder { sourceSetTreeName = 'test' }
    }
    iosSimulatorArm64()
    sourceSets {
        commonMain { dependencies { implementation 'org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2' } }
    }
}
""")
    write(root, "shared/src/commonMain/kotlin/Api.kt", "package sample\nexpect fun target(): String")
    for target in ("desktop", "android", "iosSimulatorArm64"):
        write(root, f"shared/src/{target}Main/kotlin/Platform.kt",
              f'package sample\nactual fun target() = "{target}"')

    scoped = ("--android-only", "--variant", "debug")
    conflict = tandoor(root, "import", *scoped, "--accept-gaps", ok=False)
    assert "strict comparison" in str(conflict), conflict
    assert not (root / "tandoor.lock").exists()

    result = tandoor(root, "import", *scoped)
    assert result["variant"] == "debug" and result["gaps"] == result["order"] == [], result
    assert (root / "app/tandoor.xdl").is_file()
    assert not (root / "desktop/tandoor.xdl").exists()
    config = (root / "shared/tandoor.xdl").read_text()
    assert "sample.shared" in config and "commonMain" in config and "kotlinx-coroutines-core" in config, config
    assert not re.search(r"\b(?:jvm|iosSimulatorArm64)\s*\{|desktopMain", config), config

    # Projection must not destroy the original evidence needed for later checks.
    model = ".tandoor/gradle.json"
    data = json.loads((root / model).read_text())
    modules = {m["path"]: m for m in data["modules"]}
    assert ":desktop" in modules
    for cp in ("testCompile", "testRuntime"):
        libs = [item.get("lib") for item in modules[":helper"][cp]]
        assert libs.count(f"org.jetbrains.kotlin:kotlin-test-junit:{VERSION}") == 1, libs
    assert "kotlinTestWithoutFramework" not in (root / "helper/tandoor.xdl").read_text()
    targets = modules[":shared"]["kmp"]["targets"]
    assert {"android", "jvm", "iosSimulatorArm64"} <= targets.keys()
    assert targets["jvm"]["targetName"] == "desktop"

    lock = (root / "tandoor.lock").read_bytes()
    assert targets["android"]["deviceTest"] is True
    for kind in ("compile", "runtime"):
        assert f"[{kind} :shared@androidTest debug]".encode() in lock
    saved = ("--model", model, "--offline")
    verified = tandoor(root, "check", *scoped, *saved)
    assert verified["gaps"] == verified["order"] == [], verified
    with patch.dict(os.environ, TANDOOR_STRICT_IMPORT="1"):
        check_runtime(root, message, data, scoped)
    unscoped = tandoor(root, "check", *saved, ok=False)
    assert "scope differs" in str(unscoped), unscoped

    switch = tandoor(root, "import", *saved, ok=False)
    assert "scope differs" in str(switch), switch
    assert not (root / ".tandoor/import-pending").exists()

    targets["android"]["namespace"] = "sample.drift"
    drift = write(root, "drift.json", json.dumps(data))
    mismatch = tandoor(root, "check", *scoped, "--model", str(drift), "--offline", ok=False)
    assert "KMP Android namespace or SDK differs" in str(mismatch), mismatch

    # Even a desktop Gradle script can affect Android during configuration.
    script = desktop.read_text()
    desktop.write_text(script + "\n// changed after import\n")
    stale = tandoor(root, "check", *scoped, *saved, ok=False)
    assert "saved model does not match the Gradle inputs" in str(stale), stale
    assert (root / "tandoor.lock").read_bytes() == lock
    desktop.write_text(script)

    check_tandoor_only_application(root, scoped)
    check_kotlin_arguments(root, scoped)

    # A refused reimport leaves the checkout pending, so exercise it last.
    targets["android"]["namespace"] = "sample.shared"
    modules[":helper"]["runtimeFiles"][0]["sha256"] = "0" * 64
    drift.write_text(json.dumps(data))
    refusal = tandoor(root, "import", *scoped, "--model", str(drift), "--offline", ok=False)
    assert ":helper" in str(refusal) and "runtime" in str(refusal).lower(), refusal
    print("Android-only import, locked JVM application launch, offline verification and strict refusals passed.")


if __name__ == "__main__":
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-android-only-") as tmp:
        check(Path(tmp).resolve())
