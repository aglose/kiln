"""Strict Gradle import and offline APK parity with two Kotlin compiler plugins."""
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from aidl_apt import tandoor, tandoor_env, sha256, tree_hashes
from kapt import write
from splits_locale import find_gradle


def check(root, gradle):
    write(root, "settings.gradle", '''dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "plugin"
include ":app"
''')
    write(root, "build.gradle", '''buildscript {
    repositories { google(); mavenCentral() }
    dependencies {
        classpath "com.android.tools.build:gradle:9.3.2"
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.0"
        classpath "org.jetbrains.kotlin:kotlin-allopen:2.3.0"
        classpath "org.jetbrains.kotlin:kotlin-noarg:2.3.0"
    }
}
''')
    write(root, "app/build.gradle", '''plugins {
    id "com.android.application"
    id "org.jetbrains.kotlin.plugin.allopen"
    id "org.jetbrains.kotlin.plugin.noarg"
}
android {
    namespace "sample.app"
    compileSdk 36
    defaultConfig { minSdk 24; applicationId "sample.app"; targetSdk 36; versionCode 1; versionName "1" }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
}
allOpen { annotation("sample.app.First"); annotation("sample.app.Second") }
noArg { annotation("sample.app.Second") }
''')
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    source = write(root, "app/src/main/kotlin/Open.kt", """package sample.app
annotation class First
annotation class Second
@First class Base
@Second class Child(val label: String): Base()
class End: Child("ok") { fun number() = 1 }
""")
    env = tandoor_env({"PATH": str(gradle.parent) + os.pathsep + os.environ["PATH"]})
    subprocess.run([str(gradle), ":app:compileDebugKotlin", "-q", "--no-configuration-cache"],
                   cwd=root, check=True, env=env)
    imported = tandoor(root, "import", env=env)
    assert not imported["gaps"], imported
    config = root / "app/tandoor.xdl"
    text = config.read_text()
    assert "compilerPlugins" in text and text.index("annotation=sample.app.First") < text.index("annotation=sample.app.Second")
    model = root / ".tandoor/gradle.json"
    data = json.loads(model.read_text())
    task = data["modules"][0]["tasks"]["kotlin"]
    jars = [Path(j) for j in task["pluginJars"]]
    lock = (root / "tandoor.lock").read_text()
    assert len(jars) == 2 and all(sha256(jar) in lock for jar in jars)

    # Checking a committed migration must never rewrite or approve it.
    saved = model.read_bytes()
    assert tandoor(root, "check", "--gradle", "--offline", env=env)["variant"] == "debug"
    verify = ("check", "--model", str(model), "--offline")
    assert tandoor(root, *verify)["variant"] == "debug"
    tandoor(root, *verify, "--variant", "release", ok=False)
    tandoor(root, *verify, "--gradle", ok=False)
    tandoor(root, *verify, "--accept-gaps", ok=False)
    (root / "tandoor.lock").write_text(lock.replace("[compile :app debug]", "[compile :app other]"))
    assert "no compile class path" in str(tandoor(root, *verify, ok=False))
    (root / "tandoor.lock").write_text(lock)
    script = root / "app/build.gradle"
    original = script.read_text()
    script.write_text(original + "\n// changed\n")
    assert "Gradle inputs" in str(tandoor(root, *verify, ok=False))
    script.write_text(original)
    task["pluginOptions"].reverse()
    drift = write(root, "drift.json", json.dumps(data))
    assert "Kotlin compiler plugin options" in str(tandoor(root, "check", "--model", str(drift), ok=False))
    task["pluginOptions"].reverse()
    assert (root / "tandoor.lock").read_text() == lock and config.read_text() == text
    assert model.read_bytes() == saved and not (root / ".tandoor/import-pending").exists()
    assert not list((root / ".tandoor").glob("check-*"))

    flags = ("build", "--once", "--locked", "--offline")
    initial = sha256(root / tandoor(root, "build", "--once", "--locked")["apk"])
    gradle_classes = root / "app/build/intermediates/built_in_kotlinc/debug/compileDebugKotlin/classes/sample/app"
    classes = root / ".tandoor/debug/app/kotlin/sample/app"
    assert (classes / "Child.class").is_file() and tree_hashes(classes) == tree_hashes(gradle_classes)
    assert not tandoor(root, *flags)["steps"]
    source.write_text(source.read_text().replace("number() = 1", "number() = 2"))
    edited = sha256(root / tandoor(root, *flags)["apk"])
    fresh = tandoor(root, *flags, env={"TANDOOR_OUT": str(root.parent / "clean")})
    assert initial != edited == sha256(root / fresh["apk"])

    # The comparison must reject drift in either direction, including
    # reordered options and a substituted JAR with the very same filename.
    def reject(reason):
        bad = write(root, "changed.json", json.dumps(data))
        result = tandoor(root, "import", "--model", str(bad), "--offline", ok=False)
        assert reason in str(result) and "PRIVATE" not in str(result), result

    options = task["pluginOptions"]
    options[0], options[1] = options[1], options[0]
    reject("Kotlin compiler plugin options")
    options[0], options[1] = options[1], options[0]
    options.append("org.jetbrains.kotlin.noarg:annotation=PRIVATE")
    reject("Kotlin compiler plugin options")
    options.pop()
    other = root / jars[0].name
    other.write_bytes(jars[1].read_bytes())
    task["pluginJars"][0] = str(other)
    reject("Kotlin compiler plugins")
    task["pluginJars"][0] = str(jars[0])
    task["compilerPlugins"][0]["sha256"] = "0" * 64
    reject("Kotlin compiler plugins")

    # An identical local JAR is also valid. Its lock must reject later edits.
    local = root / "app/plugin.jar"
    local.write_bytes(jars[1].read_bytes())
    config.write_text(text.replace('dep "org.jetbrains.kotlin:kotlin-noarg-compiler-plugin-embeddable:2.3.0"',
                                   'jar "plugin.jar"'))
    assert not tandoor(root, "import", "--model", str(model), "--offline")["gaps"]
    assert sha256(root / tandoor(root, *flags)["apk"]) == edited
    local.write_bytes(jars[0].read_bytes())
    tandoor(root, *flags, ok=False)
    print("AllOpen and NoArg import, class/clean APK parity, option and JAR drift checks passed.")


if __name__ == "__main__":
    gradle = find_gradle(os.environ.get("GRADLE") and Path(os.environ["GRADLE"]))
    assert gradle, "Set GRADLE to a Gradle 9.9.4 executable"
    with TemporaryDirectory() as tmp:
        check(Path(tmp) / "project", gradle)
