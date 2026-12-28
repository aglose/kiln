"""Check a Gradle composite, snapshot pins and incremental APKs against clean builds."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def run(root, *command, error=None, **env):
    result = subprocess.run(command, cwd=root, env=dict(os.environ, **env),
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=420)
    if error:
        assert result.returncode and error in result.stdout, (command, result.stdout)
    else:
        assert not result.returncode, (command, result.stdout)
    return result.stdout


def publish(root, number):
    repo = root / "repo/sample/message/1-SNAPSHOT"
    value = f"1-20261201.01020{number}-{number}"
    source = root / "publication/Message.java"
    write(source, f'package sample; public class Message {{ public static String value() {{ return "v{number}"; }} }}')
    run(root, Path(os.environ["JAVA_HOME"]) / "bin/javac", "--release", "11", "-d", source.parent, source)
    write(repo / f"message-{value}.pom", """<project><modelVersion>4.0.0</modelVersion>
<groupId>sample</groupId><artifactId>message</artifactId><version>1-SNAPSHOT</version></project>""")
    jar = repo / f"message-{value}.jar"
    with ZipFile(jar, "w") as archive:
        archive.write(source.parent / "sample/Message.class", "sample/Message.class")
    entries = "".join(f"<snapshotVersion><extension>{ext}</extension><value>{value}</value></snapshotVersion>"
                      for ext in ("pom", "jar"))
    write(repo / "maven-metadata.xml", f"""<metadata><groupId>sample</groupId><artifactId>message</artifactId>
<version>1-SNAPSHOT</version><versioning>
<snapshot><timestamp>20261201.01020{number}</timestamp><buildNumber>{number}</buildNumber></snapshot>
<snapshotVersions>{entries}</snapshotVersions></versioning></metadata>""")
    return jar, hashlib.sha256(jar.read_bytes()).hexdigest()


def project(root):
    repositories = "google(); mavenCentral(); gradlePluginPortal()"
    tools = f"""buildscript {{
    repositories {{ {repositories} }}
    dependencies {{
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.4.21"
        classpath "com.android.tools.build:gradle:9.3.2"
    }}
}}
"""
    write(root / "settings.gradle", """dependencyResolutionManagement { repositories {
    maven { url = uri("repo"); content { includeModule("sample", "message") } }
    google(); mavenCentral(); gradlePluginPortal()
} }
rootProject.name = "composite"
include ":app"
includeBuild("vendor") {
    name = "stuff"
    dependencySubstitution { substitute module("sample:alias") using project(":lib") }
}
includeBuild("../ui")
""")
    write(root / "build.gradle", tools)
    write(root / "app/build.gradle", """plugins { id "com.android.application" }
android {
    namespace "sample.app"
    compileSdk 36
    defaultConfig {
        applicationId "sample.app"
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1"
    }
}
dependencies {
    implementation "sample:alias:1"
    implementation "sample:widget:1"
    implementation "sample:message:1-SNAPSHOT"
}
""")
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root / "app/src/main/java/sample/Main.java", """package sample;
public class Main { public String greet() { return Lib.name() + Base.name() + Widget.id() + Message.value(); } }
""")
    write(root / "vendor/settings.gradle", 'rootProject.name = "vendor"; include ":lib", ":base", ":unused"')
    write(root / "vendor/build.gradle", 'subprojects { group = "sample" }')
    java = """plugins { id "java-library" }
java { sourceCompatibility = JavaVersion.VERSION_11; targetCompatibility = JavaVersion.VERSION_11 }
"""
    write(root / "vendor/unused/build.gradle", java)
    write(root / "vendor/lib/build.gradle", java + 'dependencies { api project(":base") }')
    write(root / "vendor/base/build.gradle", java)
    for name in ("Lib", "Base"):
        write(root / f"vendor/{name.lower()}/src/main/java/sample/{name}.java",
              f'package sample; public class {name} {{ public static String name() {{ return "{name}"; }} }}')
    write(root / "../ui/settings.gradle", f"""rootProject.name = "widget"
dependencyResolutionManagement {{ repositories {{ {repositories} }} }}
""")
    write(root / "../ui/build.gradle", tools + """apply plugin: "com.android.library"
group = "sample"
android {
    namespace "sample.widget"
    compileSdk 36
    defaultConfig { minSdk 24 }
}
""")
    write(root / "../ui/src/main/AndroidManifest.xml", "<manifest/>")
    write(root / "../ui/src/main/res/values/strings.xml", '<resources><string name="greeting">Hello</string></resources>')
    write(root / "../ui/src/main/java/sample/Widget.java",
          "package sample; public class Widget { public static int id() { return sample.widget.R.string.greeting; } }")


def build(root, clean=False):
    out = root / ".tandoor/debug"
    if clean:
        shutil.rmtree(out)
    run(root, "tandoor", "build", "--once", "--offline", "--locked", TANDOOR_STRICT_IMPORT="1")
    return (out / "app/app-debug.apk").read_bytes()


def check(root, gradle, offline):
    project(root)
    jar, digest = publish(root, 1)
    env = {"PATH": str(gradle / "bin") + os.pathsep + os.environ["PATH"]}
    flags = ["--offline"] if offline else []
    report = run(root, "tandoor", "import", *flags, **env)
    assert "same libraries, versions, files and order" in report, report
    data = json.loads((root / ".tandoor/gradle.json").read_text())
    assert {m["path"] for m in data["modules"]} == {":app", ":stuff:base", ":stuff:lib", ":ui"}
    assert not list((root / "vendor").glob("*/build/libs/*.jar"))
    assert not (root / "vendor/unused/tandoor.xdl").exists()
    xdl = (root / "tandoor.xdl").read_text()
    assert ":projects.stuff.lib" in xdl and ":projects.ui" in xdl and "vendor/base" in xdl, xdl
    lock = root / "tandoor.lock"
    old = lock.read_text()
    assert jar.name in old and digest in old and "[compile :stuff:lib]\n:stuff:base" in old
    assert "sample:message:1-SNAPSHOT message-1-SNAPSHOT.jar " + digest in old
    assert "../ui" in xdl and not (root / "vendor/tandoor.xdl").exists()
    run(root, gradle / "bin/gradle", ":app:assembleDebug", "-q", "--no-configuration-cache", *flags)
    print(f"Gradle {data['gradle']} assembled the app and matched every imported classpath", flush=True)
    before = build(root)
    for name, old_value, new_value in [
        ("vendor/base/src/main/java/sample/Base.java", '"Base"', '"Edited"'),
        ("../ui/src/main/res/values/strings.xml", "Hello", "Goodbye"),
    ]:
        source = root / name
        write(source, source.read_text().replace(old_value, new_value))
        edited = build(root)
        assert edited != before and edited == build(root, clean=True), name
        before = edited
    print("JVM and Android edits matched clean APKs byte for byte", flush=True)
    for name in ("vendor/settings.gradle", "vendor/build.gradle", "vendor/lib/build.gradle", "vendor/unused/build.gradle", "../ui/build.gradle"):
        script = root / name
        original = script.read_text()
        write(script, original + "\n// edit\n")
        run(root, "tandoor", "build", "--once", "--offline", "--locked", error="Gradle build files have changed",
            TANDOOR_STRICT_IMPORT="1")
        write(script, original)
    second, updated = publish(root, 2)
    assert build(root, clean=True) == before and lock.read_text() == old
    metadata = jar.parent / "maven-metadata.xml"
    contents = metadata.read_text()
    metadata.unlink()
    assert build(root, clean=True) == before
    run(root, "tandoor", "lock", "--offline", error="maven-metadata.xml")
    write(metadata, contents.replace("1-20261201.010202-2", "1-SNAPSHOT"))
    run(root, "tandoor", "lock", "--offline", error="unpinned")
    assert lock.read_text() == old
    write(metadata, contents)
    run(root, "tandoor", "lock", *flags)
    new = lock.read_text()
    assert second.name in new and updated in new and digest not in new and "[included builds]" in new
    refreshed = build(root)
    assert refreshed != before and refreshed == build(root, clean=True)
    print("Snapshot stayed pinned offline, rejected bad metadata and refreshed to a clean-equivalent APK")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    with TemporaryDirectory() as folder:
        check(Path(folder).resolve() / "main", args.gradle_home.resolve(), args.offline)
