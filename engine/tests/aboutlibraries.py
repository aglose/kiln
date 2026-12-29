#!/usr/bin/env python3
"""Compare AboutLibraries 15.3.0 indexes with Gradle for Android apps, libraries and KMP."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aidl_apt import tandoor, sha256

NAME = "res/raw/aboutlibraries.json"
PLUGIN = "com.mikepenz.aboutlibraries.plugin"
SETTINGS = """\
pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "aboutcheck"
"""
ROOT = f"""\
plugins {{
    id "com.android.application" version "9.3.3" apply false
    id "com.android.library" version "9.3.3" apply false
    id "com.android.kotlin.multiplatform.library" version "9.3.3" apply false
    id "org.jetbrains.kotlin.multiplatform" version "2.5.0" apply false
    id "{PLUGIN}" version "15.3.0" apply false
    id "{PLUGIN}.android" version "15.3.0" apply false
}}
"""
KOTLINX = "org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2"


def write(root, name, text):
    file = root / name
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text, encoding="utf-8")
    return file


# In a Groovy closure, `collect { ... }` calls Groovy's own collect method.
def android(kind, name, about="", dependencies='implementation "org.jetbrains:annotations:13.0"', plugin=PLUGIN + ".android", extra=""):
    app = f'applicationId "sample.{name}"; targetSdk 36; versionCode 1; versionName "1.0"' if kind == "application" else ""
    return f"""\
plugins {{
    id "com.android.{kind}"
    {f'id "{plugin}"' if plugin else ""}
}}
android {{
    namespace "sample.{name}"
    compileSdk 36
    defaultConfig {{ minSdk 24; {app} }}
}}
dependencies {{ {dependencies} }}
{f"aboutLibraries {{ {about} }}" if plugin else ""}
{extra}
"""


def kmp(name, about):
    return f"""\
plugins {{
    id "org.jetbrains.kotlin.multiplatform"
    id "com.android.kotlin.multiplatform.library"
    id "{PLUGIN}"
}}
kotlin {{
    android {{
        namespace = "sample.{name}"; compileSdk = 36; minSdk = 24
        androidResources {{ enable = true }}
    }}
    sourceSets {{ commonMain {{ dependencies {{ implementation "{KOTLINX}" }} }} }}
}}
aboutLibraries {{ {about} }}
"""


def packed(archive):
    with ZipFile(archive) as z:
        return z.read(NAME)


def import_errors(root, env, *args):
    return [e["message"] for e in tandoor(root, "import", *args, env=env, ok=False)["errors"]]


def check(root, gradle, offline, download_spdx=False):
    write(root, "settings.gradle", SETTINGS + "include ':app', ':library', ':shared', ':empty', ':consumer'\n")
    write(root, "build.gradle", ROOT)
    # Keep the default test independent of a third-party SPDX text server.
    # Optionally verify the plugin's downloaded license texts as well.
    mode = "" if download_spdx else "offlineMode = true"
    write(root, "app/build.gradle", android("application", "app", mode + """
        collect.configPath = file("../config")
        export { prettyPrint = true }
        license { strictMode = com.mikepenz.aboutlibraries.plugin.StrictMode.FAIL
                  allowedLicenses.addAll("Apache-2.0", "house")
                  allowedLicensesMap = ["MIT": ["org.slf4j"]] }
    """, f'implementation "{KOTLINX}"; implementation "org.slf4j:slf4j-api:2.0.17"; implementation project(":library")'))
    write(root, "config/libraries/custom.json", json.dumps({
        "uniqueId": "sample:custom", "artifactVersion": "1.0", "name": "Caf\u00e9 \U0001f525 \"quoted\"",
        "description": "Line\nbreak\t/ \\ \u2028", "website": "https://example.com/?a=1&b=<2>",
        "developers": [{"name": "J\u00f6rg"}], "licenses": ["house"]}, ensure_ascii=False))
    write(root, "config/licenses/house.json", json.dumps({
        "hash": "house", "name": "House license", "url": "https://example.com/license", "content": "Text\nof it"}))
    write(root, "library/build.gradle", android("library", "library", "offlineMode = true"))
    # The plugin's androidMain variant does not match the android classpath
    # prefix. Check its default empty index and a custom populated index.
    write(root, "shared/build.gradle", kmp("shared", """
        offlineMode = true
        collect.configPath = file("../config")
        export { excludeFields.addAll("developers", "License.url") }
    """))
    write(root, "empty/build.gradle", kmp("empty", ""))
    write(root, "consumer/build.gradle", android("application", "consumer", dependencies='implementation project(":shared")', plugin=None))
    for module in ["app", "consumer"]:
        write(root, module + "/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n').chmod(0o755)
    write(root, "gradle.properties", "android.useAndroidX=true\norg.gradle.workers.max=2\norg.gradle.jvmargs=-Xmx1536m -XX:ActiveProcessorCount=2\norg.gradle.daemon.idletimeout=60000\n")

    args = ["--offline"] if offline else []
    env = dict(os.environ)
    subprocess.run([gradle, *args, "-q", "--max-workers=2", ":app:assembleDebug", ":consumer:assembleDebug",
                    ":library:bundleDebugAar", ":shared:bundleAndroidMainAar", ":empty:bundleAndroidMainAar"], cwd=root, check=True)
    reference = {
        "app": packed(root / "app/build/outputs/apk/debug/app-debug.apk"),
        "consumer": packed(root / "consumer/build/outputs/apk/debug/consumer-debug.apk"),
        **{m: packed(next((root / m / "build/outputs/aar").glob("*.aar"))) for m in ["library", "shared", "empty"]}}
    for module, task in [("app", "debug"), ("library", "debug"), ("shared", "androidMain"), ("empty", "androidMain")]:
        assert reference[module] == (root / module / f"build/generated/aboutLibraries/{task}" / NAME).read_bytes()
    assert reference["consumer"] == reference["shared"]
    ids = {m: {x["uniqueId"] for x in json.loads(reference[m])["libraries"]} for m in reference}
    assert {"sample:custom", "org.slf4j:slf4j-api", "org.jetbrains.kotlinx:kotlinx-coroutines-core"} <= ids["app"], ids
    assert ids["shared"] == {"sample:custom"} and "org.jetbrains:annotations" in ids["library"], ids
    assert reference["empty"] == b'{"libraries":[],"licenses":{}}'
    licenses = json.loads(reference["app"])["licenses"]
    assert licenses["house"]["content"] == "Text\nof it", licenses
    if download_spdx:
        assert all(x.get("content") for x in licenses.values()), "license texts missing"
    assert b"\\u00e9" in reference["app"] and b"\n    " in reference["app"]
    for module in ["app", "library", "shared", "empty", "consumer"]:
        shutil.rmtree(root / module / "build")

    report = tandoor(root, "import", "--variant", "debug", *args, env=env)
    assert not report["gaps"] and any(note.startswith("AboutLibraries ") for note in report["advice"]), report
    assert not list(root.glob("*/build/generated/aboutLibraries")), "import ran the Gradle task"
    build = ("build", "--locked", "--once", "--offline")

    def outputs(env):
        made = {m: root / tandoor(root, *build, ":" + m, env=env)["apk"] for m in ["app", "consumer"]}
        made |= {m: root / tandoor(root, *build, ":" + m, "--target", "android", env=env)["aar"] for m in ["shared", "empty"]}
        return made

    first = outputs(env)
    for module, archive in first.items():
        assert packed(archive) == reference[module], module
    assert not tandoor(root, *build, ":app", env=env)["steps"]
    clean = outputs(dict(env, TANDOOR_OUT=str(root / "clean")))
    assert {m: sha256(f) for m, f in first.items()} == {m: sha256(f) for m, f in clean.items()}

    check_invalidation(root, build, env)


def check_invalidation(root, build, env):
    custom = root / "config/libraries/custom.json"
    script = root / "app/build.gradle"
    # Each input of the index stops the build until another import.
    def stops(text, *command):
        report = tandoor(root, *(command or (*build, ":app")), env=env, ok=False)
        assert text in str(report), report

    lock = root / "tandoor.lock"
    valid = lock.read_text(encoding="utf-8")
    lock.write_text(valid.replace("House license", "Other license"), encoding="utf-8")
    stops("AboutLibraries metadata")
    lock.write_text(valid, encoding="utf-8")
    original = custom.read_text(encoding="utf-8")
    custom.write_text(original.replace("1.0", "2.0"), encoding="utf-8")
    stops("AboutLibraries definitions changed")
    custom.write_text(original, encoding="utf-8")
    # A running server must notice an edit outside the source folders too.
    live = ("build", "--locked", "--offline", ":app")
    # A failed resource step can force a rebuild, so verify the result of
    # recovery before checking the next no-op.
    original_apk = sha256(root / "clean/debug/app/app-debug.apk")

    def recovered():
        apk = root / tandoor(root, *live, env=env)["apk"]
        assert sha256(apk) == original_apk
        assert not tandoor(root, *live, env=env)["steps"]

    try:
        recovered()
        custom.write_text(original.replace("1.0", "3.0"), encoding="utf-8")
        stops("AboutLibraries definitions changed", *live)
        custom.write_text(original, encoding="utf-8")
        recovered()
    finally:
        subprocess.run(["tandoor", "stop"], cwd=root, env=env, check=True, stdout=subprocess.DEVNULL)
    added = write(root, "config/libraries/added.json", "{}")
    stops("AboutLibraries definitions changed")
    added.unlink()
    hidden = root / "copy.json"
    custom.rename(hidden)
    custom.symlink_to(hidden)
    stops("AboutLibraries definitions changed")
    custom.unlink()
    hidden.rename(custom)
    gradle_text = script.read_text()
    script.write_text(gradle_text + "\n// changed\n")
    stops("Gradle inputs for AboutLibraries changed")
    script.write_text(gradle_text)
    stops("AboutLibraries", "lock", "--offline")
    assert lock.read_text(encoding="utf-8") == valid
    rebuilt = root / tandoor(root, *build, ":app", env=env)["apk"]
    assert sha256(rebuilt) == original_apk, "undo must restore the build"
    clash = write(root, "app/src/main/res/raw/aboutlibraries.json", "{}")
    stops("duplicate AboutLibraries resource")
    clash.unlink()

    snapshot = json.loads((root / ".tandoor/gradle.json").read_text())
    modified = root / "modified.json"
    for field in ["plugin", "sha256", "resource", "taskVariant", "config", "consumers"]:
        altered = json.loads(json.dumps(snapshot))
        next(m for m in altered["modules"] if m["path"] == ":app")["aboutLibraries"][field] = "different"
        modified.write_text(json.dumps(altered))
        errors = str(import_errors(root, env, "--model", str(modified)))
        if field == "resource" and "invalid aboutLibrariesResource" in errors:
            continue
        assert "AboutLibrariesPluginAndroid" in errors and "prepareLibraryDefinitionsDebug wired to" in errors, (field, errors)
    clash_model = next(m for m in snapshot["modules"] if m["path"] == ":app")
    clash_model["plugins"].append("other.AboutLibrariesPluginAndroid")
    modified.write_text(json.dumps(snapshot))
    assert "AboutLibrariesPluginAndroid" in str(import_errors(root, env, "--model", str(modified)))
    print("AboutLibraries indexes match Gradle in APKs and AARs, clean and warm builds agree, stale inputs refused")


def check_refusals(root, gradle, offline):
    """One module for each setting whose result Tandoor cannot promise to reproduce."""
    task = 'tasks.matching { it.name == "prepareLibraryDefinitionsDebug" }.configureEach'
    fail = "offlineMode = true; license { strictMode = com.mikepenz.aboutlibraries.plugin.StrictMode.FAIL; "
    offline_mode = "offlineMode = true"
    unsafe = {
        "timestamp": ("offlineMode = true; export { includeMetaData = true }", ""),
        "remotelicense": ("collect.fetchRemoteLicense = true", ""),
        "remotefunding": ("collect.fetchRemoteFunding = true", ""),
        "action": (offline_mode, task + " { doLast { println 'extra' } }"),
        "condition": (offline_mode, task + " { onlyIf { true } }"),
        "disabled": (offline_mode, task + " { enabled = false }"),
        # The plugin sets outputFile during task configuration. Override the
        # realized task so the intended destination reaches the model.
        "output": (offline_mode, 'gradle.projectsEvaluated { tasks.getByName("prepareLibraryDefinitionsDebug").outputFile.set(layout.buildDirectory.file("elsewhere.json")) }'),
        "dependson": (offline_mode, "tasks.register('other'); " + task + " { dependsOn 'other' }"),
        "outside": ('offlineMode = true; collect.configPath = new File(System.getProperty("java.io.tmpdir"))', ""),
        "nolicenses": (fail + "}", ""),
        "wronglicense": (fail + 'allowedLicenses.add("MIT") }', ""),
        # Gradle matches whole identifiers here, not their prefixes.
        "prefix": (fail + 'allowedLicenses.add("MIT"); allowedLicensesMap = ["Apache-2.0": ["org.jet"]] }', ""),
    }
    safe = {
        "plain": (offline_mode, ""),
        "group": (fail + 'allowedLicenses.add("MIT"); allowedLicensesMap = ["Apache-2.0": ["org.jetbrains", "org.jetbrains.kotlin"]] }', ""),
    }
    write(root, "settings.gradle", SETTINGS + "".join(f"include ':{m}'\n" for m in [*unsafe, *safe]))
    write(root, "build.gradle", ROOT)
    write(root, "gradle.properties", "android.useAndroidX=true\norg.gradle.workers.max=2\norg.gradle.jvmargs=-Xmx1536m -XX:ActiveProcessorCount=2\norg.gradle.daemon.idletimeout=60000\n")
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n').chmod(0o755)
    for module, (about, extra) in [*unsafe.items(), *safe.items()]:
        write(root, module + "/build.gradle", android("library", module, about, extra=extra))
    errors = import_errors(root, dict(os.environ), "--variant", "debug", *(["--offline"] if offline else []))
    saved = root / ".tandoor/gradle.json"
    assert saved.exists(), errors
    model = {m["path"][1:]: m for m in json.loads(saved.read_text())["modules"]}
    assert {m for m in unsafe if model[m].get("aboutLibraries")} == set(), "unsafe index accepted"
    assert {m for m in safe if not model[m].get("aboutLibraries")} == set(), "safe index refused"
    plugin, = [e for e in errors if "AboutLibrariesPluginAndroid" in e]
    assert all(":" + m in plugin for m in unsafe) and not any(":" + m in plugin for m in safe), plugin
    for module in unsafe:
        if module != "disabled":
            assert f":{module}:prepareLibraryDefinitionsDebug wired to" in str(errors), (module, errors)
    # Confirm which policies Gradle itself rejects.
    run = subprocess.run([gradle, *(["--offline"] if offline else []), "-q", "--continue",
                          *(f":{m}:prepareLibraryDefinitionsDebug" for m in ["nolicenses", "wronglicense", "prefix", "group"])],
                         cwd=root, text=True, capture_output=True)
    failed = {m for m in ["nolicenses", "wronglicense", "prefix", "group"] if f"':{m}:prepareLibraryDefinitionsDebug'" in run.stderr}
    assert run.returncode and failed == {"nolicenses", "wronglicense", "prefix"}, run.stderr
    print(f"AboutLibraries refused {len(unsafe)} settings and accepted {len(safe)}")


if __name__ == "__main__":
    os.environ.setdefault("JAVA_TOOL_OPTIONS", "-XX:ActiveProcessorCount=2")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--part", choices=["parity", "refusals"])
    parser.add_argument("--download-spdx", action="store_true")
    args = parser.parse_args()
    for name, run in [("parity", check), ("refusals", check_refusals)]:
        if args.part in (None, name):
            with TemporaryDirectory() as directory:
                options = {"download_spdx": args.download_spdx} if name == "parity" else {}
                run(Path(directory).resolve(), args.gradle_home.resolve() / "bin/gradle", args.offline, **options)
