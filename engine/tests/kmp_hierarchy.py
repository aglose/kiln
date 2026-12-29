"""Import a shared KotlinConf-style source graph and verify each target's inputs."""
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import APPLE_NATIVE, TANDOOR, VERSION, tandoor, write


def check(root):
    gradle = os.environ.get("GRADLE") or next(
        Path.home().glob(".gradle/wrapper/dists/gradle-9.9.4-bin/*/gradle-9.9.4/bin/gradle"), None)
    assert gradle, "Set GRADLE to the Gradle 9.9.4 executable"
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n').chmod(0o755)
    write(root, "settings.gradle", """pluginManagement { repositories { mavenCentral(); google(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { mavenCentral(); google() } }
rootProject.name = 'hierarchy'
include ':shared'
""")
    write(root, "shared/build.gradle", """plugins {
    id 'org.jetbrains.kotlin.multiplatform' version 'VERSION'
    id 'com.android.kotlin.multiplatform.library' version '9.3.2'
}
kotlin {
    jvm { compilerOptions { moduleName.set("desktopShared") } }
    android { namespace = 'sample.shared'; compileSdk = 36; minSdk = 24 }
    iosSimulatorArm64()
    iosArm64()
    applyDefaultHierarchyTemplate()
    sourceSets {
        def nonWeb = create('nonWebMain') {
            dependsOn(commonMain)
            dependencies { implementation 'org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2' }
        }
        def nonAndroid = create('nonAndroidMain') { dependsOn(commonMain) }
        jvmMain.dependsOn(nonWeb)
        jvmMain.dependsOn(nonAndroid)
        iosMain.dependsOn(nonWeb)
        iosMain.dependsOn(nonAndroid)
        androidMain.dependsOn(nonWeb)
    }
}
""".replace("VERSION", VERSION))
    def source(name, body):
        return write(root, f"shared/src/{name}Main/kotlin/{name}.kt", "package sample\n" + body + "\n")

    # Kotlin puts the name of the module into the name of an internal member.
    source("common", "class Common { internal fun hidden() = 1 }")
    source("nonWeb", "expect fun target(): String\nfun job() = kotlinx.coroutines.Job().isActive")
    extra = source("nonAndroid", 'fun other() = "one"')
    source("jvm", 'actual fun target() = other()')
    source("ios", 'actual fun target() = other()')
    source("android", 'actual fun target() = "android"')
    subprocess.run(["./gradlew", ":shared:jvmJar", ":shared:bundleAndroidMainAar", "--no-configuration-cache", "-q"], cwd=root, check=True)
    result = tandoor(root, "import")
    assert not result["gaps"], result
    config = root / "shared/tandoor.xdl"
    text = config.read_text()
    assert 'customSourceSets' in text and 'nonAndroidMain' in text and 'nonWebMain' in text, text
    model = root / ".tandoor/gradle.json"
    tandoor(root, "check", "--model", str(model))

    def build(target, offline=False):
        return tandoor(root, "build", ":shared", "--target", target, "--locked", *(["--offline"] if offline else []))

    def inspect_jar(path):
        with ZipFile(path) as jar:
            return jar.namelist(), jar.read("sample/Common.class")

    def inspect(path):
        if path.suffix == ".aar":
            with ZipFile(path) as aar:
                return inspect_jar(io.BytesIO(aar.read("classes.jar")))
        return inspect_jar(path)

    gradle_build = root / "shared/build"
    theirs = {
        "jvm": inspect(gradle_build / "libs/shared-jvm.jar")[1],
        "android": inspect(gradle_build / "outputs/aar/shared.aar")[1],
    }
    assert b"hidden$desktopShared" in theirs["jvm"]
    assert b"hidden$hierarchy_shared" in theirs["android"]

    def hashes(offline=False):
        jars = {}
        for target, product in [("android", "aar"), ("jvm", "jar")]:
            output = Path(build(target, offline)[product])
            members, ours = inspect(output)
            assert ours == theirs[target], f"{target}: Common differs from Gradle's"
            assert "sample/NonWebKt.class" in members, members
            assert ("sample/NonAndroidKt.class" in members) == (target == "jvm"), members
            jars[target] = hashlib.sha256(output.read_bytes()).hexdigest()
        if APPLE_NATIVE:
            file = Path(build("iosSimulatorArm64", offline)["klib"])
            jars["ios"] = hashlib.sha256(file.read_bytes()).hexdigest()
        return jars

    before = hashes()
    original = extra.read_text()
    extra.write_text(original.replace("one", "two"))
    assert not build("android", True)["steps"]
    edited = hashes(True)
    assert edited["android"] == before["android"] and edited["jvm"] != before["jvm"]
    if APPLE_NATIVE:
        assert edited["ios"] != before["ios"]
    subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
    for target in ["main", "debug"] + (["iosSimulatorArm64"] if APPLE_NATIVE else []):
        shutil.rmtree(root / ".tandoor" / target)
    assert hashes(True) == edited
    extra.write_text(original)
    assert hashes(True) == before
    data = json.loads(model.read_text())
    shared = next(m for m in data["modules"] if m["path"] == ":shared")
    shared["kmp"]["sourceSets"]["jvmMain"]["dependsOn"].remove("nonAndroidMain")
    changed = write(root, "changed.json", json.dumps(data))
    error = tandoor(root, "check", "--model", str(changed), ok=False)
    assert "jvm main source set hierarchy differs" in str(error), error
    for target in ["android", "jvm"]:
        data = json.loads(model.read_text())
        shared = next(m for m in data["modules"] if m["path"] == ":shared")
        shared["kmp"]["targets"][target]["moduleName"] += "x"
        changed = write(root, "changed.json", json.dumps(data))
        error = tandoor(root, "check", "--model", str(changed), ok=False)
        assert f"KMP {target} Kotlin module name differs" in str(error), error
    print("KMP custom hierarchy import, target isolation, edit, clean, undo and drift checks passed.")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-hierarchy-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
