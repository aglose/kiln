"""Compare Google Services 4.6.0 resources with Gradle for debug, release and profile capture."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from unittest.mock import patch

from aboutlibraries import import_errors, write
from aidl_apt import sha256, tandoor, tandoor_bin, tree_hashes

SETTINGS = """\
pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "services"
include ":app"
"""
APP = """\
plugins {
    id "com.android.application" version "9.6.0-alpha08"
    id "com.google.gms.google-services" version "4.6.0"
}
android {
    namespace "sample.services"
    compileSdk 36
    // Release lint adds separate task edges outside this resource comparison.
    lint { checkReleaseBuilds = false }
    defaultConfig {
        applicationId "sample.services"
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1.0"
    }
    buildTypes {
        debug { applicationIdSuffix ".debug"; signingConfig = null }
        nonMinifiedRelease {
            initWith release
            debuggable = false
            signingConfig = null
            matchingFallbacks = ["release"]
        }
    }
}
"""


def client(package, variant):
    return {
        "client_info": {
            "mobilesdk_app_id": f"1:123456789:android:{variant}",
            "android_client_info": {"package_name": package},
        },
        "api_key": [{"current_key": f"synthetic-{variant}"}],
    }


def check(root, gradle):
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" --no-daemon --max-workers=1 "$@"\n').chmod(0o755)
    write(root, "gradle.properties", "org.gradle.jvmargs=-Xmx768m -XX:ActiveProcessorCount=2\n")
    write(root, "settings.gradle", SETTINGS)
    write(root, "app/build.gradle", APP)
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    config = write(root, "app/google-services.json", json.dumps({
        "project_info": {"project_number": "123456789", "project_id": "synthetic"},
        "client": [client("sample.services", "release"), client("sample.services.debug", "debug")],
    }))
    tasks = {name: f"process{name[0].upper() + name[1:]}GoogleServices"
             for name in ("debug", "release", "nonMinifiedRelease")}
    subprocess.run(["./gradlew", "-q", *(f":app:{task}" for task in tasks.values())], cwd=root, check=True)
    # Neither import nor build should be able to reuse Gradle's generated XML.
    baseline = (root / "app/build/generated/res").rename(root / "baseline")
    for variant, task in tasks.items():
        expected = baseline / task
        # Profile capture keeps the production application ID.
        selected = "debug" if variant == "debug" else "release"
        assert f"synthetic-{selected}" in (expected / "values/values.xml").read_text()
        report = tandoor(root, "import", "--variant", variant)
        assert report["gaps"] == report["order"] == [], report
        tandoor(root, "check", "--model", ".tandoor/gradle.json", "--variant", variant, "--offline")
        # Gradle's XML tasks do not fetch platform tools such as AAPT2. Prime the
        # dependency store, then rebuild offline without reusing any build output.
        build = ("build", ":app", "--variant", variant, "--locked", "--once")

        def assemble(output, *flags):
            assert not output.exists()
            result = tandoor(root, *build, *flags, env={"TANDOOR_OUT": str(output), "TANDOOR_CACHE": "off"})
            apk = Path(result["apk"])
            assert apk.is_relative_to(output) and apk.name.endswith("-unsigned.apk"), result
            actual = tree_hashes(output / variant / "app/generated-res/google-services")
            assert actual == tree_hashes(expected), (actual, tree_hashes(expected))
            return sha256(apk)

        original = assemble(root / f"prime-{variant}")
        clean = root / f"offline-{variant}"
        rebuilt = assemble(clean, "--offline")
        assert rebuilt == original, f"{variant} APK differed on clean offline rebuild"
        print(f"{variant} Google Services resources match Gradle and the clean offline APK matches")
        if variant in ("debug", "nonMinifiedRelease"):
            extra = write(root, f"app/src/{variant}/google-services.json", config.read_text())
            errors = tandoor(root, *build, "--offline", ok=False,
                             env={"TANDOOR_OUT": str(clean), "TANDOOR_CACHE": "off"})["errors"]
            assert any("Google Services" in error["message"] for error in errors), errors
            extra.unlink()
            print(f"Locked build refused a new {variant} Google Services input")

    def refused(reason):
        errors = import_errors(root, dict(os.environ), "--variant", "debug")
        assert any("processDebugGoogleServices" in error for error in errors), errors
        print(f"Refused {reason}")

    write(root, "app/build.gradle", APP + """
tasks.matching { it.name == "processDebugGoogleServices" }.configureEach { enabled = false }
""")
    refused("disabled debug Google Services task")
    write(root, "app/build.gradle", APP)
    write(root, "app/src/debug/google-services.json", config.read_text())
    refused("variant-specific Google Services input")
    (root / "app/src/debug/google-services.json").unlink()
    optional(root, config)


def optional(root, config):
    """A project that owns its lock, whose debug build may go without the file."""
    # Such a script leaves the plugin off in a fresh clone.
    write(root, "app/build.gradle", APP.replace('version "4.6.0"', 'version "4.6.0" apply false').replace(
        "\nandroid {", '\nif (file("google-services.json").exists()) apply plugin: "com.google.gms.google-services"\nandroid {', 1))
    services = config.read_text()
    config.unlink()
    (root / ".tandoor/import-pending").unlink()
    script = root / "app/tandoor.xdl"
    strict = script.read_text()
    assert strict.count("googleServices {}") == 1, strict
    # Keep what the import locked, such as the device tests, but no import.
    file = root / "tandoor.lock"
    file.write_text("\n\n".join(s for s in file.read_text().split("\n\n") if not s.startswith("[import]")))

    def build(variant, output, ok=True):
        return tandoor(root, "build", ":app", "--variant", variant, "--locked", "--once", ok=ok,
                       env={"TANDOOR_OUT": str(root / output), "TANDOOR_CACHE": "off"})

    def lock(text):
        script.write_text(text)
        for variant in ("debug", "release"):
            subprocess.run([tandoor_bin(), "lock", "--variant", variant], cwd=root, check=True)
        return file.read_bytes()

    locked = lock(strict)
    assert b"[import]" not in locked
    assert "needs google-services.json" in str(build("debug", "strict", ok=False))
    # Going without does not change what is locked, and neither does the file.
    assert lock(strict.replace("googleServices {}", "googleServices { optionalIn [:debug] }")) == locked
    for variant, same in (("debug", True), ("release", False)):
        report = tandoor(root, "check", "--gradle", "--variant", variant, ok=same)
        assert same or "GoogleServices" in str(report), report
    assert "needs google-services.json" in str(build("release", "owned", ok=False))
    without = build("debug", "owned")
    assert any("without Firebase" in warning["message"] for warning in without["warnings"]), without
    original = sha256(Path(without["apk"]))

    config.write_text(services)
    full = build("debug", "owned")
    assert not full["warnings"] and sha256(Path(full["apk"])) != original, full
    assert sha256(Path(build("debug", "clean-full")["apk"])) == sha256(Path(full["apk"]))
    build("release", "owned")
    data = json.loads(services)
    data["client"] = [client("sample.services", "release")]
    config.write_text(json.dumps(data))
    assert sha256(Path(build("debug", "owned")["apk"])) == original
    config.write_text(services)
    build("debug", "owned")
    config.unlink()
    assert sha256(Path(build("debug", "owned")["apk"])) == original
    assert sha256(Path(build("debug", "clean-without")["apk"])) == original
    assert file.read_bytes() == locked
    print("Debug builds with and without Google Services equal their clean builds, and release needs the file")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    gradle = parser.parse_args().gradle_home.resolve() / "bin/gradle"
    with TemporaryDirectory() as directory, patch.dict(os.environ):
        # Keep dependency caches, but isolate Firebase's App Check lookup.
        root = Path(directory).resolve()
        home = root / "home"
        home.mkdir()
        os.environ.pop("TANDOOR_OUT", None)
        os.environ.setdefault("GRADLE_USER_HOME", str(Path.home() / ".gradle"))
        os.environ.setdefault("TANDOOR_STORE", str(Path.home() / ".cache/tandoor"))
        os.environ.update(HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"))
        os.environ["JAVA_TOOL_OPTIONS"] = os.environ.get("JAVA_TOOL_OPTIONS", "") + f' -Duser.home="{home}"'
        check(root, gradle)
