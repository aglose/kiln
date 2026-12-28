"""End-to-end verification of deterministic generated assets in Tandoor and Gradle import."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from splits_locale import find_gradle

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def tandoor(root, *args, env=None, ok=True):
    result = subprocess.run(["tandoor", *args, "--json"], cwd=root, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == ok, (result.returncode, report, result.stderr)
    return report


def dex_contains(archive, text):
    return any(text in archive.read(name) for name in archive.namelist()
               if name.startswith("classes") and name.endswith(".dex"))


def check_engine():
    with TemporaryDirectory() as directory:
        root = Path(directory) / "example"
        shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                        ignore=shutil.ignore_patterns(".tandoor"))
        greeting = root / "greeting"
        patches = greeting / "patches"
        patches.mkdir()
        (patches / "first.json").write_bytes(b'{"v":1}\n')
        (patches / "second.json").write_bytes(b'{"v":2}\n')
        tree = greeting / "tree"
        (tree / "keep").mkdir(parents=True)
        (tree / "skip").mkdir(parents=True)
        (tree / "keep/nested.json").write_bytes(b'{"nested":true}\n')
        (tree / "skip/ignored.json").write_bytes(b'{"ignored":true}\n')
        (tree / "top.json").write_bytes(b'{"top":true}\n')
        (tree / "top.tmp").write_bytes(b'tmp\n')

        def select(names):
            (root / "local.properties").write_text(f"config_patches={names}\n", encoding="utf-8")

        select("second.json, first.json")

        xdl = greeting / "tandoor.xdl"
        original_xdl = xdl.read_text(encoding="utf-8")
        xdl.write_text(original_xdl.rstrip()[:-1] + """
  buildConfig [PATCHES: { assetNames "configPatches" }]
  generatedAssets [
    configPatches: { sourceDir "patches", fromList { localProperty "config_patches", otherwise "" } },
    filtered: { from ["tree"], into "cfg", include ["**/*.json"], exclude ["skip/", "top.json"], flatten true },
    rootOnly: { from ["tree"], into "root", include ["*.json", "*.tmp"], exclude ["*.tmp"] },
  ]
}
""", encoding="utf-8")

        cold = tandoor(root, "build", "--once", "--locked")
        apk = root / cold["apk"]
        assert any(s["step"] == ":greeting assets" for s in cold["steps"]), cold["steps"]
        with ZipFile(apk) as archive:
            assert archive.read("assets/first.json") == b'{"v":1}\n'
            assert archive.read("assets/second.json") == b'{"v":2}\n'
            assert archive.read("assets/cfg/nested.json") == b'{"nested":true}\n'
            assert archive.read("assets/root/top.json") == b'{"top":true}\n'
            assert "assets/cfg/ignored.json" not in archive.namelist()
            assert "assets/root/top.tmp" not in archive.namelist()
            assert "assets/root/keep/nested.json" not in archive.namelist()
            assert dex_contains(archive, b"second.json,first.json"), archive.namelist()
        config = root / ".tandoor/debug/greeting/generated/java/tandoor/example/greeting/BuildConfig.java"
        assert 'PATCHES = "second.json,first.json"' in config.read_text()
        baseline_sha = hashlib.sha256(apk.read_bytes()).hexdigest()

        # Unchanged rebuild runs zero steps and preserves APK bytes.
        warm = tandoor(root, "build", "--once", "--locked", "--offline")
        assert not warm["steps"], warm["steps"]
        assert hashlib.sha256(apk.read_bytes()).hexdigest() == baseline_sha

        # Editing a generated asset input reruns only :greeting assets and :app apk,
        # and matches a clean build in a fresh output directory byte for byte.
        second = patches / "second.json"
        second.write_bytes(b'{"v":42}\n')
        edited = tandoor(root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in edited["steps"]] == [":greeting assets", ":app apk"], edited["steps"]
        edited_sha = hashlib.sha256(apk.read_bytes()).hexdigest()
        assert edited_sha != baseline_sha
        with ZipFile(apk) as archive:
            assert archive.read("assets/second.json") == b'{"v":42}\n'

        def compare_clean(case):
            clean_out = Path(directory) / case
            clean = tandoor(root, "build", "--once", "--locked", "--offline",
                         env=dict(os.environ, TANDOOR_OUT=str(clean_out)))
            clean_apk = root / clean["apk"]
            assert clean_apk.resolve().is_relative_to(clean_out.resolve())
            assert clean_apk.read_bytes() == apk.read_bytes(), case

        compare_clean("edited")

        # Reverting the input restores the exact original APK checksum.
        second.write_bytes(b'{"v":2}\n')
        reverted = tandoor(root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in reverted["steps"]] == [":greeting assets", ":app apk"], reverted["steps"]
        assert hashlib.sha256(apk.read_bytes()).hexdigest() == baseline_sha

        # The staged file map is identical, but the ordered selection and BuildConfig change.
        select("first.json,second.json")
        ordered = tandoor(root, "build", "--once", "--locked", "--offline")
        assert any(s["step"] == ":greeting assets" for s in ordered["steps"]), ordered
        assert 'PATCHES = "first.json,second.json"' in config.read_text()
        with ZipFile(apk) as archive:
            assert dex_contains(archive, b"first.json,second.json"), archive.namelist()
        assert hashlib.sha256(apk.read_bytes()).hexdigest() != baseline_sha
        compare_clean("ordered")

        # Empty selection clears stale files while retaining unrelated generated assets.
        select("")
        tandoor(root, "build", "--once", "--locked", "--offline")
        assert 'PATCHES = ""' in config.read_text()
        with ZipFile(apk) as archive:
            assert not {"assets/first.json", "assets/second.json"}.intersection(archive.namelist())
            assert archive.read("assets/cfg/nested.json") == b'{"nested":true}\n'
        compare_clean("empty")
        assert not tandoor(root, "build", "--once", "--locked", "--offline")["steps"]

        select("second.json,second.json")
        dup_fail = tandoor(root, "build", "--once", "--locked", "--offline", ok=False)
        assert "duplicate generated asset" in json.dumps(dup_fail), dup_fail

        select("missing.json")
        missing_fail = tandoor(root, "build", "--once", "--locked", "--offline", ok=False)
        assert "missing generated asset" in json.dumps(missing_fail), missing_fail

        # Removing generatedAssets cleans stale staged outputs and removes entries from the APK.
        (root / "local.properties").unlink()
        xdl.write_text(original_xdl.rstrip()[:-1] + '  buildConfig [PATCHES: ""]\n}\n', encoding="utf-8")
        cleaned = tandoor(root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in cleaned["steps"]] == [":greeting assets", ":app apk"], cleaned["steps"]
        with ZipFile(apk) as archive:
            for name in ("assets/first.json", "assets/second.json", "assets/cfg/nested.json"):
                assert name not in archive.namelist(), name
    print("Engine generatedAssets checks passed (cold, warm, edit, revert, order, empty, clean byte-for-byte, errors, cleanup)")


def check_gradle_import(gradle_bin):
    """Verify model.init.gradle accepts only pure declarative Copy/Sync asset tasks."""
    script = Path(__file__).resolve().parents[1] / "import/model.init.gradle"
    with TemporaryDirectory() as directory:
        root = Path(directory)
        model = root / "model.json"
        (root / "settings.gradle").write_text("""\
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "assets-import"
include ":app"
""", encoding="utf-8")
        (root / "build.gradle").write_text("""\
buildscript {
    repositories { google(); mavenCentral() }
    dependencies { classpath "com.android.tools.build:gradle:8.13.0" }
}
""", encoding="utf-8")
        (root / "app/src/main").mkdir(parents=True)
        (root / "app/src/main/AndroidManifest.xml").write_text("<manifest><application/></manifest>", encoding="utf-8")
        (root / "app/patches").mkdir(parents=True)
        (root / "app/patches/a.json").write_text('{"a":1}\n', encoding="utf-8")
        (root / "app/patches/b.json").write_text('{"b":2}\n', encoding="utf-8")
        (root / "app/build/intermediate").mkdir(parents=True)
        (root / "app/build/intermediate/gen.json").write_text('{"g":1}\n', encoding="utf-8")
        (root / "app/build.gradle").write_text("""\
plugins { id "com.android.application" }
android {
    namespace "org.example.assets"
    compileSdk 36
    defaultConfig {
        applicationId "org.example.assets"
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1"
    }
}
def cleanCopy = tasks.register("copyDeclarative", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/declarative"))
    include("*.json")
    exclude("*.tmp")
}
def emptySync = tasks.register("syncEmpty", Sync) {
    from([])
    into(layout.buildDirectory.dir("generated/assets/empty"))
}
def selected = providers.gradleProperty("selected").get().split(",").collect { file("patches/$it") }
def ordered = tasks.register("syncSelected", Sync) {
    from(project.files(selected))
    into(layout.buildDirectory.dir("generated/assets/selected"))
}
def treeCopy = tasks.register("copyTree", Copy) {
    from(project.fileTree("patches"))
    into(layout.buildDirectory.dir("generated/assets/tree"))
}
def onlyIfCopy = tasks.register("copyOnlyIf", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/onlyIf"))
    onlyIf { false }
}
def releaseOnlyCopy = tasks.register("copyReleaseOnly", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/releaseOnly"))
}
def debugOnlyCopy = tasks.register("copyDebugOnly", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/debugOnly"))
}
def filteredCopy = tasks.register("copyFiltered", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/filtered"))
    filter { it }
}
def closureInclude = tasks.register("copyClosureInclude", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/closureInc"))
    include { it.name.endsWith(".json") }
}
def doLastCopy = tasks.register("copyDoLast", Copy) {
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/doLast"))
    doLast { throw new GradleException("must not execute") }
}
def upstream = tasks.register("upstreamGen") {
    doLast { throw new GradleException("must not execute") }
}
def chainedCopy = tasks.register("copyChained", Copy) {
    dependsOn upstream
    from(file("patches/a.json"))
    into(layout.buildDirectory.dir("generated/assets/chained"))
}
def fromBuildCopy = tasks.register("copyFromBuild", Copy) {
    from(file("build/intermediate/gen.json"))
    into(layout.buildDirectory.dir("generated/assets/fromBuild"))
}
def copyLike = tasks.register("copyLike") {
    def src = file("patches/a.json")
    def dest = layout.buildDirectory.dir("generated/assets/copyLike")
    inputs.file(src)
    outputs.dir(dest)
    doLast {
        project.copy { from(src); into(dest) }
    }
}
def imperativeTask = tasks.register("copyImperative") {
    doLast { throw new GradleException("must not execute") }
}
["declarative", "empty", "selected", "tree", "onlyIf", "filtered", "closureInc", "doLast", "chained", "fromBuild", "copyLike"].each { dir ->
    android.sourceSets.main.assets.srcDirs += layout.buildDirectory.dir("generated/assets/$dir").get().asFile.path
}
android.sourceSets.release.assets.srcDirs += layout.buildDirectory.dir("generated/assets/releaseOnly").get().asFile.path
android.sourceSets.debug.assets.srcDirs += layout.buildDirectory.dir("generated/assets/debugOnly").get().asFile.path
afterEvaluate {
    tasks.named("preDebugBuild") {
        dependsOn cleanCopy, emptySync, ordered, treeCopy, onlyIfCopy, releaseOnlyCopy, debugOnlyCopy, filteredCopy, closureInclude, doLastCopy, chainedCopy, fromBuildCopy, copyLike, imperativeTask
    }
}
""", encoding="utf-8")
        subprocess.run(
            [str(gradle_bin), "tandoorModel", "-q", "-Pselected=b.json,a.json",
             "--no-configuration-cache", "--no-daemon", "-I", str(script)],
            cwd=root,
            check=True,
            env=dict(os.environ, TANDOOR_MODEL=str(model), TANDOOR_VARIANT="debug"),
        )
        data = json.loads(model.read_text(encoding="utf-8"))
        app = next(m for m in data["modules"] if m["path"] == ":app")
        gen = {g["name"]: g for g in (app.get("generatedAssets") or [])}
        assert sorted(gen) == ["copyDeclarative", "syncEmpty", "syncSelected"], gen
        assert [Path(p).name for p in gen["syncSelected"]["from"]] == ["b.json", "a.json"], gen
        assert [Path(p).resolve() for p in gen["copyDeclarative"]["from"]] == [(root / "app/patches/a.json").resolve()], gen
        assert gen["copyDeclarative"]["include"] == ["*.json"], gen
        assert gen["copyDeclarative"]["exclude"] == ["*.tmp"], gen
        assert gen["syncEmpty"]["from"] == [], gen
        work = app["extraWork"]
        for allowed in ("copyDeclarative", "syncEmpty", "syncSelected"):
            assert not any(allowed in w for w in work), (allowed, work)
        for blocked in ("copyTree", "copyOnlyIf", "copyReleaseOnly", "copyDebugOnly", "copyFiltered", "copyClosureInclude", "copyDoLast", "copyChained", "copyFromBuild", "copyLike", "copyImperative"):
            assert any(blocked in w for w in work), (blocked, work)
        assert "added actions on :app:copyLike" in work, work
        assert "task :app:copyLike wired to :app:preDebugBuild" in work, work
        assert not (root / "app/build/generated/assets/copyLike").exists()
    print("Gradle model.init.gradle declarative Copy inspection check passed")


# The shape of DuckDuckGo's copyConfigPatches at the pinned revision, with other names.
IMPERATIVE = """\
plugins { id "com.android.PLUGIN" }

def selectedItems() {
    def chosen = ""

    // The file of this module comes first.
    def localFile = project.file('local.properties')
    if (localFile.exists()) {
        def localValues = new Properties()
        localFile.withInputStream { localValues.load(it) }

        if (localValues.getProperty('PROPERTY')) {
            chosen = localValues.getProperty('PROPERTY').toString()
            println "Items from local.properties: $chosen"
        }
    }

    if (project.rootProject.hasProperty('PROPERTY')) {
        chosen = project.rootProject.property('PROPERTY').toString()
        println "Items from the command line: $chosen"
    }

    return chosen
}

android {
    namespace "org.example.NAME"
    compileSdk 36
    buildFeatures { buildConfig = true }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
    defaultConfig {
        minSdk 24
        SETTINGS
        def chosen = selectedItems()
        def chosenNames = []

        if (chosen) {
            chosen.split(',').each { itemPath ->
                def item = new File(itemPath.trim())
                if (item.exists()) {
                    def itemName = item.getName()
                    if (chosenNames.contains(itemName)) {
                        throw new GradleException("Duplicate item: '$itemName'.")
                    }
                    chosenNames.add(itemName)
                } else {
                    println "Item not found: ${item.absolutePath}"
                }
            }
        }

        buildConfigField "String", "ITEMS", "\\"${chosenNames.join(',')}\\""
    }
}

tasks.register('copyItems') {
    def target = layout.buildDirectory.dir("generated/assets/items").get().asFile
    def chosen = selectedItems()

    doLast {
        // remove what an earlier selection left
        if (target.exists()) {
            target.listFiles().each { file ->
                if (file.name.endsWith('.json')) {
                    file.delete()
                    println "Removed: ${file.absolutePath}"
                }
            }
            if (target.listFiles().length == 0) {
                target.delete()
            }
        }

        if (chosen) {
            def names = []
            chosen.split(',').each { itemPath ->
                def item = new File(itemPath.trim())
                if (item.exists()) {
                    def itemName = item.getName()
                    if (names.contains(itemName)) {
                        throw new GradleException("Duplicate item: '$itemName'.")
                    }
                    names.add(itemName)

                    if (!target.exists()) {
                        target.mkdirs()
                    }

                    def output = new File(target, itemName)
                    output.bytes = item.bytes
                    println "Copied: ${item.absolutePath} -> ${output.absolutePath}"
                } else {
                    println "Warning: not found: ${item.absolutePath}"
                }
            }
        }
    }
}

android.sourceSets.main.assets.srcDirs += layout.buildDirectory.dir("generated/assets/items").get().asFile.path

afterEvaluate {
    tasks.matching { it.name.contains('preBuild') }.configureEach { task ->
        task.dependsOn copyItems
    }
    copyItems.outputs.upToDateWhen { false }
}
"""


def imperative(name, prop, plugin="library", settings="", edits=()):
    script = IMPERATIVE
    for old, new in edits:
        assert old in script, (name, old)
        script = script.replace(old, new)
    for old, new in (("PLUGIN", plugin), ("PROPERTY", prop), ("NAME", name), ("SETTINGS", settings)):
        script = script.replace(old, new)
    return script


def imperative_project(root, scripts, root_script=""):
    includes = "".join(f'include ":{name}"\n' for name in scripts)
    (root / "settings.gradle").write_text(
        'dependencyResolutionManagement { repositories { google(); mavenCentral() } }\n'
        f'rootProject.name = "imperative"\n{includes}', encoding="utf-8")
    (root / "build.gradle").write_text("""\
buildscript {
    repositories { google(); mavenCentral() }
    dependencies {
        classpath "com.android.tools.build:gradle:9.3.2"
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.0"
    }
}
""" + root_script, encoding="utf-8")
    for name, script in scripts.items():
        (root / name / "src/main").mkdir(parents=True)
        (root / name / "src/main/AndroidManifest.xml").write_text("<manifest><application/></manifest>", encoding="utf-8")
        (root / name / "build.gradle").write_text(script, encoding="utf-8")


def check_imperative_model(gradle):
    """Only the exact, live action is recognized. Every changed one stays a named gap."""
    action = "                    output.bytes = item.bytes\n"
    registered = "tasks.register('copyItems') {"
    late = "\nafterEvaluate {"
    hidden = "\ntasks.register('copy' + 'Items') {\n    def target = layout.buildDirectory.dir('generated/assets/items').get().asFile\n    def chosen = selectedItems()\n    doLast { new File(target, chosen).text = 'other' }\n}\n"
    altered = {
        "extraStatement": [(action, action + "                    new File(target, 'extra.json').text = '{}'\n")],
        "transformed": [(action, "                    output.text = item.text.trim()\n")],
        "renamed": [("new File(target, itemName)", "new File(target, itemName.toLowerCase())")],
        "exceptionCall": [("Duplicate item: '$itemName'.", "Duplicate item: ${itemName.toUpperCase()}")],
        "otherHelper": [("    return chosen\n", "    return chosen.reverse()\n")],
        "secondAction": [(late, "\ntasks.named('copyItems') { doLast { println 'more' } }\n" + late)],
        "firstAction": [(late, "\ntasks.named('copyItems') { doFirst { println 'more' } }\n" + late)],
        "replacedAction": [(late, "\ntasks.named('copyItems') {\n    def target = layout.buildDirectory.dir('generated/assets/items').get().asFile\n    def chosen = selectedItems()\n    actions.clear()\n    doLast { new File(target, chosen).text = 'other' }\n}\n" + late)],
        "decoy": [(registered, "if (false) {\n" + registered),
                  ("\nandroid.sourceSets", "\n}" + hidden + "android.sourceSets")],
        "aliasedType": [("plugins {", "import java.lang.RuntimeException as GradleException\n\nplugins {")],
        "ownPrintln": [("def selectedItems()", "void println(Object text) { new java.io.File('other').text = text }\n\ndef selectedItems()")],
        "onlyIfTask": [(registered, registered + "\n    onlyIf { true }")],
        "chained": [(late, "\ntasks.register('before') { doLast { } }\ntasks.named('copyItems') { dependsOn 'before' }\n" + late)],
        "debugOnly": [("android.sourceSets.main", "android.sourceSets.debug")],
        "scriptValue": [], "projectMember": [], "relativePath": [], "missingFile": [], "buildOutput": [], "emptyEntry": [],
    }
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        for name in ("b.json", "a.json"):
            (root / name).write_text(name, encoding="utf-8")
        (root / "build").mkdir()
        (root / "build/out.json").write_text("{}", encoding="utf-8")
        both = f"{root}/b.json, {root}/a.json"
        values = {name: both for name in altered}
        values.update(relativePath="b.json", missingFile=f"{root}/b.json,{root}/none.json",
                      buildOutput=f"{root}/build/out.json", emptyEntry=f"{root}/b.json,,{root}/a.json",
                      byProperty=both, sortedField=both)
        scripts = {name: imperative(name, "items." + name, edits=edits) for name, edits in altered.items()}
        scripts["projectMember"] = imperative("projectMember", "description")
        scripts["byProperty"] = imperative("byProperty", "items.byProperty")
        scripts["byLocalFile"] = imperative("byLocalFile", "items.byLocalFile")
        scripts["nothing"] = imperative("nothing", "items.nothing")
        scripts["sortedField"] = imperative("sortedField", "items.sortedField",
                                            edits=[("${chosenNames.join(',')}", "${chosenNames.sort(false).join(',')}")])
        for unset in ("scriptValue", "projectMember"):
            del values[unset]
        imperative_project(root, scripts, f"ext.set('items.scriptValue', '{both}')\n")
        (root / "byLocalFile/local.properties").write_text(f"items.byLocalFile={root}/a.json,{root}/b.json\n", encoding="utf-8")
        model = root / "model.json"
        subprocess.run([str(gradle), "tandoorModel", "-q", *(f"-Pitems.{k}={v}" for k, v in values.items()),
                        "--no-configuration-cache", "--no-daemon", "-I",
                        str(Path(__file__).resolve().parents[1] / "import/model.init.gradle")],
                       cwd=root, check=True, stdout=subprocess.DEVNULL,
                       env=dict(os.environ, TANDOOR_MODEL=str(model), TANDOOR_VARIANT="debug"))
        modules = {m["path"][1:]: m for m in json.loads(model.read_text(encoding="utf-8"))["modules"]}
        for name, files in {"byProperty": ["b.json", "a.json"], "byLocalFile": ["a.json", "b.json"],
                            "nothing": [], "sortedField": ["b.json", "a.json"]}.items():
            found, = modules[name]["generatedAssets"]
            assert found["fromProperty"] == "items." + name, found
            assert found["from"] == [str(root / f) for f in files], found
            work = [w for w in modules[name]["extraWork"] if "copyItems" in w]
            assert work == ([f"unverified property use for :{name}:copyItems"] if name == "sortedField" else []), work
            field = modules[name]["android"]["constants"]["ITEMS"]
            assert field.get("assetNames") == (None if name == "sortedField" else "copyItems"), (name, field)
        for name in altered:
            work = modules[name]["extraWork"]
            assert not modules[name].get("generatedAssets"), (name, modules[name]["generatedAssets"])
            assert f"added actions on :{name}:copyItems" in work, (name, work)
            assert any(w.startswith(f"task :{name}:copyItems wired to ") for w in work), (name, work)
            assert not (root / name / "build/generated/assets/items").exists(), name
    print(f"The importer recognized 4 unmodified imperative generators and refused {len(altered)} altered ones")


def check_imperative_build(gradle):
    """Import an unmodified generator, follow its property, and match Gradle and clean builds."""
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve() / "project"
        root.mkdir()
        script = imperative("app", "items", "application", 'applicationId "org.example.app"; targetSdk 36; versionCode 1; versionName "1"')
        imperative_project(root, {"app": script})
        inputs = Path(directory).resolve() / "inputs"
        inputs.mkdir()
        for name in ("first.json", "second.json"):
            (inputs / name).write_text(name + "\n", encoding="utf-8")
        first, second = (str(inputs / name) for name in ("first.json", "second.json"))
        env = {k: v for k, v in os.environ.items() if not k.startswith("ORG_GRADLE_PROJECT_")}
        env["PATH"] = str(gradle.parent) + os.pathsep + env["PATH"]
        local = root / "app/local.properties"

        def select(*paths):
            local.write_text("items=" + ",".join(paths) + "\n", encoding="utf-8")

        def assets(apk):
            with ZipFile(apk) as archive:
                return {n: archive.read(n) for n in archive.namelist() if n.startswith("assets/")}

        select(second, first)
        assert not (root / "app/build").exists()
        report = tandoor(root, "import", "--once", env=env)
        assert report["gaps"] == report["order"] == [], report
        xdl = (root / "app/tandoor.xdl").read_text(encoding="utf-8")
        assert 'copyItems: { fromProperty "items" }' in xdl and '{ assetNames "copyItems" }' in xdl, xdl
        assert str(inputs) not in xdl + (root / "tandoor.lock").read_text(encoding="utf-8")
        assert not (root / "app/build/generated/assets/items").exists(), "The import ran the generator"

        def compare(case, expected, names, env=env, with_gradle=False):
            built = tandoor(root, "build", "--once", "--locked", "--offline", env=env)
            apk = root / built["apk"]
            assert assets(apk) == expected, case
            config = root / ".tandoor/debug/app/generated/java/org/example/app/BuildConfig.java"
            assert f'ITEMS = "{names}"' in config.read_text(encoding="utf-8"), case
            out = Path(directory) / ("clean-" + case)
            clean = tandoor(root, "build", "--once", "--locked", "--offline", env=dict(env, TANDOOR_OUT=str(out)))
            assert (root / clean["apk"]).resolve().is_relative_to(out.resolve())
            assert (root / clean["apk"]).read_bytes() == apk.read_bytes(), case
            shutil.rmtree(out)
            assert not tandoor(root, "build", "--once", "--locked", "--offline", env=env)["steps"], case
            if with_gradle:
                subprocess.run([str(gradle), ":app:assembleDebug", "-q", "--no-daemon"], cwd=root, check=True,
                               env=env, stdout=subprocess.DEVNULL)
                assert assets(root / "app/build/outputs/apk/debug/app-debug.apk") == expected, case
                generated, = (root / "app/build/generated/source/buildConfig").rglob("BuildConfig.java")
                assert f'ITEMS = "{names}"' in generated.read_text(encoding="utf-8"), case
            return built

        tandoor(root, "build", "--once", env=env)
        both = {"assets/first.json": b"first.json\n", "assets/second.json": b"second.json\n"}
        compare("both", both, "second.json,first.json", with_gradle=True)
        Path(second).write_text("edited\n", encoding="utf-8")
        edited = compare("edited", both | {"assets/second.json": b"edited\n"}, "second.json,first.json")
        assert [s["step"] for s in edited["steps"]] == [":app assets", ":app apk"], edited["steps"]
        select(first)
        compare("fewer", {"assets/first.json": b"first.json\n"}, "first.json")
        # A project property wins over the module's file, even an empty one.
        compare("override", {"assets/second.json": b"edited\n"}, "second.json",
                env=dict(env, ORG_GRADLE_PROJECT_items=second), with_gradle=True)
        compare("emptyOverride", {}, "", env=dict(env, ORG_GRADLE_PROJECT_items=""), with_gradle=True)
        local.unlink()
        compare("none", {}, "")
        # What the action would skip or resolve elsewhere is an error here.
        for value, says in ((str(inputs / "none.json"), "missing generated asset"),
                            ("inputs/first.json", "must be absolute"),
                            (first + "," + first, "duplicate generated asset")):
            select(value)
            failed = tandoor(root, "build", "--once", "--locked", "--offline", env=env, ok=False)
            assert says in json.dumps(failed), failed
        # The same project with a changed action must not import.
        select(first)
        build = root / "app/build.gradle"
        build.write_text(script.replace("output.bytes = item.bytes", "output.bytes = item.bytes.reverse()"), encoding="utf-8")
        refused = json.dumps(tandoor(root, "check", "--gradle", "--offline", "--once", env=env, ok=False))
        assert "added actions on :app:copyItems" in refused, refused
    print("An imperative generator imported unmodified matched Gradle's assets and clean builds through edits")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle", type=Path, help="Optional path to gradle executable for importer check")
    parser.add_argument("--imperative", action="store_true", help="Only check the import of imperative generators, with Gradle 9.9.4")
    args = parser.parse_args()
    if args.imperative:
        gradle = find_gradle(args.gradle)
        if gradle is None:
            raise SystemExit("Install Gradle 9.9.4 or put it on PATH")
        check_imperative_model(gradle)
        check_imperative_build(gradle)
        raise SystemExit
    check_engine()
    if args.gradle:
        check_gradle_import(args.gradle)
