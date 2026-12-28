#!/usr/bin/env python3
"""Exercise strict Android-only import and saved-model checks with real Gradle."""
import json
import os
from pathlib import Path
import re
from tempfile import TemporaryDirectory

from kmp import VERSION, tandoor, write


def check(root):
    gradle = os.environ.get("GRADLE") or next(
        Path.home().glob(".gradle/wrapper/dists/gradle-9.9.4-bin/*/gradle-9.9.4/bin/gradle"), None)
    assert gradle, "Set GRADLE to the Gradle 9.9.4 executable"
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n').chmod(0o755)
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
    write(root, "helper/build.gradle", """plugins { id 'org.jetbrains.kotlin.jvm' }
dependencies { testImplementation 'org.jetbrains.kotlin:kotlin-test:VERSION' }
test { useJUnit() }
""".replace("VERSION", VERSION))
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
    desktop.write_text(desktop.read_text() + "\n// changed after import\n")
    stale = tandoor(root, "check", *scoped, *saved, ok=False)
    assert "saved model does not match the Gradle inputs" in str(stale), stale
    assert (root / "tandoor.lock").read_bytes() == lock
    print("Android-only import, full model retention, offline verification and strict refusals passed.")


if __name__ == "__main__":
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-android-only-") as tmp:
        check(Path(tmp).resolve())
