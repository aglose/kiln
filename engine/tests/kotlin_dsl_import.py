"""Verify strict 0-gap Kotlin DSL (.gradle.kts) import with Gradle 9.9.4 and rejection of user spoof plugins."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def default_gradle_home():
    dists = Path.home() / ".gradle/wrapper/dists/gradle-9.9.4-bin"
    matches = sorted(dists.glob("*/gradle-9.9.4"))
    assert matches, f"Gradle 9.9.4 not found under {dists}"
    return matches[0]


def tandoor(root, *args, env=None, ok=True):
    result = subprocess.run(
        ["tandoor", *args, "--json"],
        cwd=root,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
    )
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == ok, (result.returncode, report, result.stderr)
    return report


def create_wrapper(root, gradle_bin):
    root.mkdir(parents=True, exist_ok=True)
    wrapper = root / "gradlew"
    wrapper.write_text(
        f'#!/bin/sh\nexec "{gradle_bin}" "$@"\n',
        encoding="utf-8",
    )
    wrapper.chmod(0o755)


def check(gradle_home, offline):
    gradle_bin = gradle_home / "bin/gradle"
    assert gradle_bin.is_file(), f"Missing gradle binary at {gradle_bin}"
    env = dict(os.environ)

    # 1. Pure Kotlin DSL (.gradle.kts) project with root + subproject build.gradle.kts + local file repo.
    with TemporaryDirectory() as directory:
        root = Path(directory) / "kts-demo"
        create_wrapper(root, gradle_bin)
        local_repo = root / "local-m2"
        local_repo.mkdir(parents=True)
        write(
            root / "gradle/libs.versions.toml",
            """\
[versions]
kotlin = "2.3.0"
[plugins]
kotlin-jvm = { id = "org.jetbrains.kotlin.jvm", version.ref = "kotlin" }
""",
        )
        write(
            root / "settings.gradle.kts",
            """\
dependencyResolutionManagement {
    repositories {
        maven { url = uri("local-m2") }
        google()
        mavenCentral()
    }
}
rootProject.name = "kts-demo"
include(":lib")
includeBuild("extra")
""",
        )
        write(
            root / "extra/settings.gradle.kts",
            'rootProject.name = "extra"\n',
        )
        write(
            root / "extra/build.gradle.kts",
            """\
plugins {
    `java-library`
}
group = "example.extra"
version = "1.0"
java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}
""",
        )
        write(
            root / "extra/src/main/java/example/extra/Helper.java",
            """\
package example.extra;
public final class Helper {
    public static String value() { return "extra"; }
}
""",
        )
        write(
            root / "build.gradle.kts",
            """\
// Root Kotlin DSL script triggers Gradle's built-in KotlinScriptBasePlugin on ":".
extra["demo"] = true
""",
        )
        write(
            root / "lib/build.gradle.kts",
            """\
plugins {
    `java-library`
}
dependencies {
    implementation("example.extra:extra:1.0")
}
java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}
""",
        )
        write(
            root / "lib/src/main/java/example/Hello.java",
            """\
package example;
import example.extra.Helper;
public final class Hello {
    public static String greet() { return "hi " + Helper.value(); }
}
""",
        )

        args = ["import"] + (["--offline"] if offline else [])
        report = tandoor(root, *args, env=env, ok=True)
        assert report["gaps"] == [], report
        assert any(note.startswith("Gradle supplies the Kotlin DSL accessors report") for note in report["advice"]), report

        model = json.loads((root / ".tandoor/gradle.json").read_text(encoding="utf-8"))
        plugin_cls = "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptBasePlugin_Decorated"
        assert plugin_cls in model["plugins"], model["plugins"]
        assert plugin_cls in model["inactiveTools"], model["inactiveTools"]
        lib_mod = next(m for m in model["modules"] if m["path"] == ":lib")
        assert plugin_cls in lib_mod["plugins"], lib_mod["plugins"]
        assert plugin_cls in lib_mod["inactiveTools"], lib_mod["inactiveTools"]
        extra_mod = next(m for m in model["modules"] if m["path"] == ":extra")
        assert plugin_cls in extra_mod["plugins"], extra_mod["plugins"]
        assert plugin_cls in extra_mod["inactiveTools"], extra_mod["inactiveTools"]

        # Verify local repository URI was normalized to file:/// (no single-slash file:/ in tandoor.xdl).
        root_xdl = (root / "tandoor.xdl").read_text(encoding="utf-8")
        assert "file:///" in root_xdl and '"file:/' not in root_xdl.replace('"file:///', ''), root_xdl

        # Verify the imported project builds cleanly with Tandoor without gaps.
        built = tandoor(root, "build", "--once", "--locked", "--offline", env=env, ok=True)
        assert built["ok"], built

    # 2. A custom user plugin sharing the simple name KotlinScriptBasePlugin MUST still be rejected.
    with TemporaryDirectory() as directory:
        root = Path(directory) / "kts-spoof"
        create_wrapper(root, gradle_bin)
        write(
            root / "gradle/libs.versions.toml",
            """\
[versions]
kotlin = "2.3.0"
[plugins]
kotlin-jvm = { id = "org.jetbrains.kotlin.jvm", version.ref = "kotlin" }
""",
        )
        write(
            root / "settings.gradle.kts",
            """\
rootProject.name = "kts-spoof"
include(":lib")
""",
        )
        write(
            root / "buildSrc/build.gradle.kts",
            """\
plugins {
    `java-gradle-plugin`
}
""",
        )
        write(
            root / "buildSrc/src/main/java/com/acme/KotlinScriptBasePlugin.java",
            """\
package com.acme;
import org.gradle.api.Plugin;
import org.gradle.api.Project;
public class KotlinScriptBasePlugin implements Plugin<Project> {
    @Override public void apply(Project project) {}
}
""",
        )
        write(
            root / "lib/build.gradle.kts",
            """\
plugins {
    `java-library`
}
apply<com.acme.KotlinScriptBasePlugin>()
java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}
""",
        )
        write(
            root / "lib/src/main/java/example/Hello.java",
            "package example;\npublic final class Hello {}\n",
        )

        args = ["import"] + (["--offline"] if offline else [])
        refused = tandoor(root, *args, env=env, ok=False)
        messages = [e["message"] for e in refused["errors"]]
        assert any("the plugin KotlinScriptBasePlugin (:lib)" in m for m in messages), messages

    print(f"Kotlin DSL 0-gap import and spoof rejection verified ({gradle_home.name})")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", nargs="?", type=Path, default=default_gradle_home())
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    check(args.gradle_home.resolve(), args.offline)
