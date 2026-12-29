#!/usr/bin/env python3
"""Compare Compose Multiplatform 1.13 resource import with a live Gradle build."""
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import time
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write


# Keep this in the fixture settings so Tandoor imports the same order as Gradle.
CENTRAL_MIRROR = "https://maven-central.storage-download.googleapis.com/maven2/"
REPOSITORIES = f"maven {{ url = uri('{CENTRAL_MIRROR}') }}; mavenCentral(); google()"
SETTINGS = f"""pluginManagement {{ repositories {{ {REPOSITORIES}; gradlePluginPortal() }} }}
dependencyResolutionManagement {{ repositories {{ {REPOSITORIES} }} }}
rootProject.name = 'resource-fixture'
include ':shared'
"""


def check_repositories(project):
    # The XDL formatter can wrap the repository list.
    expected = f'repositories ["{CENTRAL_MIRROR}", :mavenCentral, :google'
    assert "".join(expected.split()) in "".join(project.split()), "Imported repository order changed"


def resources(archive, prefix=""):
    with ZipFile(archive) as package:
        return {name.removeprefix(prefix): package.read(name) for name in package.namelist()
                if name.startswith(prefix + "composeResources/") and not name.endswith("/")}


def resolution_issue(output):
    """Only emit fixed categories. Gradle --info can include URLs and local paths."""
    # A successful repository fallback can leave unrelated HTTP errors
    # before Gradle's actual failure summary on an --info run.
    failure = output.rpartition("FAILURE:")[2]
    if any(marker in failure for marker in ("Compilation error", "Compilation failed", "Compilation failure")):
        return "compilation failed", False
    dependency = any(marker in failure for marker in (
        "was not found in any of the following sources", "Could not resolve", "Could not download",
    ))
    evidence = output if dependency else failure
    errors = set(re.findall(r"(?:status code |HTTP(?:/\d(?:\.\d)?)? )([45]\d\d)\b", evidence, re.I))
    if errors:
        retryable = any(status.startswith("5") or status in ("408", "429") for status in errors)
        return "HTTP " + ", ".join(sorted(errors)), retryable
    for marker, category in (
        ("was not found in any of the following sources", "plugin unavailable"),
        ("Read timed out", "read timeout"),
        ("Connection reset", "connection reset"),
        ("Could not resolve", "dependency unavailable"),
        ("Could not download", "download unavailable"),
    ):
        if marker in evidence:
            return category, True
    return None, False


def generate_resources(root):
    cmd = ["./gradlew", ":shared:jvmJar", ":shared:generateActualResourceCollectorsForAndroidMain",
           "--no-configuration-cache"]
    for delay in (30, 60, None):
        # Revalidate even cached misses on the final attempt. Keep verbose
        # diagnostics in memory so a repository failure can be classified.
        flags = ["-q"] if delay else ["--refresh-dependencies", "--no-daemon", "--info"]
        done = subprocess.run(cmd + flags, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if not done.returncode:
            return
        issue, retryable = resolution_issue(done.stdout)
        if not retryable or delay is None:
            if delay is not None and issue in (None, "compilation failed"):
                print(done.stdout[-3000:], flush=True)
            else:
                print(f"Compose fixture failed ({issue or 'Gradle build failure'}).", flush=True)
            done.check_returncode()
        print(f"Compose fixture failed ({issue}), retrying in {delay}s.", flush=True)
        time.sleep(delay)


def check(root):
    gradle = os.environ.get("GRADLE") or next(
        Path.home().glob(".gradle/wrapper/dists/gradle-9.9.4-bin/*/gradle-9.9.4/bin/gradle"), None)
    assert gradle, "Set GRADLE to the Gradle 9.9.4 executable"
    write(root, "gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n').chmod(0o755)
    write(root, "settings.gradle", SETTINGS)
    # Hot reload adds a separate plugin and a jvmDev compilation.
    properties = write(root, "gradle.properties", "org.jetbrains.compose.hot.reload.disable=true\n")
    script = write(root, "shared/build.gradle", """plugins {
    id 'org.jetbrains.kotlin.multiplatform' version '2.5.0'
    id 'org.jetbrains.kotlin.plugin.compose' version '2.5.0'
    id 'org.jetbrains.compose' version '1.13.0'
    id 'com.android.kotlin.multiplatform.library' version '9.3.2'
}
kotlin {
    jvm()
    android { namespace = 'sample.shared'; compileSdk = 36; minSdk = 24; androidResources.enable = true }
    sourceSets.commonMain.dependencies {
        api 'org.jetbrains.compose.runtime:runtime:1.13.0'
        api 'org.jetbrains.compose.components:components-resources:1.13.0'
    }
}
compose.resources {
    packageOfResClass = 'sample.generated.resources'
    nameOfResClass = 'UiRes'
    publicResClass = true
}
""")
    write(root, "shared/src/commonMain/composeResources/values/strings.xml",
          '<resources><string name="hello">Hello!</string></resources>')
    write(root, "shared/src/commonMain/composeResources/files/sample.txt", "payload")
    source = write(root, "shared/src/commonMain/kotlin/Use.kt", """package sample
import sample.generated.resources.*
fun greeting() = UiRes.string.hello
""")
    # Populate the real generated source directories before strict import.
    generate_resources(root)
    expected = resources(next((root / "shared/build/libs").glob("*.jar")))
    assert set(expected) == {"composeResources/sample.generated.resources/" + path
                             for path in ("values/strings.commonMain.cvr", "files/sample.txt")}, expected
    result = tandoor(root, "import")
    assert not result["gaps"], result
    check_repositories((root / "tandoor.xdl").read_text())
    xdl = root / "shared/tandoor.xdl"
    original = xdl.read_text()
    settings = [('packageOfResClass "sample.generated.resources"', 'packageOfResClass "other.resources"'),
                ('nameOfResClass "UiRes"', 'nameOfResClass "Res"'),
                ('publicResClass true', 'publicResClass false')]
    assert "composeResources {" in original and all(a in original for a, _ in settings), original
    model = root / ".tandoor/gradle.json"
    tandoor(root, "check", "--model", str(model))
    jar = tandoor(root, "build", ":shared", "--target", "jvm", "--locked")["jar"]
    aar = tandoor(root, "build", ":shared", "--target", "android", "--locked")["aar"]
    assert resources(jar) == resources(aar, "assets/") == expected
    for old, new in settings:
        xdl.write_text(original.replace(old, new))
        error = tandoor(root, "check", "--model", str(model), ok=False)
        assert "Compose resource settings differ" in str(error), error
    xdl.write_text(original)
    data = json.loads(model.read_text())
    shared = next(m for m in data["modules"] if m["path"] == ":shared")
    assert "sourceDirectory" not in shared["kmp"]["composeResources"] and "sourceDirectory" not in original
    shared["kmp"]["composeResources"]["plugin"] = "0" * 64
    changed = write(root, "changed.json", json.dumps(data))
    error = tandoor(root, "check", "--model", str(changed), ok=False)
    assert "plugin ComposePlugin" in str(error), error

    gradle_text = script.read_text()
    # Gradle's defaults must agree with leaving both optional XDL fields out.
    script.write_text(gradle_text.replace("nameOfResClass = 'UiRes'", "").replace("publicResClass = true", ""))
    xdl.write_text(original.replace(settings[1][0], "").replace(settings[2][0], ""))
    source.write_text(source.read_text().replace("UiRes.string", "Res.string"))
    result = tandoor(root, "import", "--offline")
    assert not result["gaps"], result
    xdl.write_text(original)
    source.write_text(source.read_text().replace("Res.string", "UiRes.string"))

    def refused(text, reason):
        script.write_text(text)
        error = tandoor(root, "import", "--offline", ok=False)
        assert reason in str(error), error

    extra = "build/generated/compose/resourceGenerator/kotlin/custom"
    write(root, f"shared/{extra}/Other.kt", "class Other")
    refused(gradle_text + f"kotlin.sourceSets.commonMain.kotlin.srcDir('{extra}')\n", "custom KMP source directory")
    refused(gradle_text.replace("packageOfResClass = 'sample.generated.resources'", ""),
            "explicit packageOfResClass")
    refused(gradle_text + "compose.resources { generateResClass = never }\n", "Compose resource generation")
    refused(gradle_text + "tasks.named('generateComposeResClass') { enabled = false }\n",
            "Compose Multiplatform resource task settings")
    refused(gradle_text + """def extra = tasks.register('extraInput') { doLast { throw new GradleException('must not run') } }
tasks.named('generateResourceAccessorsForCommonMain') { dependsOn extra }
""", "Compose Multiplatform resource task settings")
    refused(gradle_text + "tasks.named('assembleJvmMainResources') { enabled = false }\n",
            "Compose Multiplatform resource preparation or packaging")
    refused(gradle_text + """compose.resources {
    customDirectory('commonMain', providers.provider { layout.projectDirectory.dir('elsewhere') })
}
""", "Compose Multiplatform resource directories")
    platform = write(root, "shared/src/jvmMain/composeResources/files/platform.txt", "more")
    refused(gradle_text, "Compose Multiplatform resource directories")
    platform.unlink()
    platform.parent.rmdir()
    platform.parent.parent.rmdir()
    properties.write_text("")
    refused(gradle_text, "plugin ComposeHotReloadPlugin")
    properties.write_text("org.jetbrains.compose.hot.reload.disable=true\n")

    def override(path, source_set="commonMain"):
        return gradle_text + f"""compose.resources {{
    customDirectory('{source_set}', providers.provider {{ layout.projectDirectory.dir('{path}') }})
}}
"""

    module = root / "shared"
    reason = "Compose Multiplatform resource directories"
    directory = "resources/ui"
    custom = module / directory
    custom.parent.mkdir()
    default = module / "src/commonMain/composeResources"
    default.rename(custom)
    default.mkdir()
    refused(override(directory), reason)
    default.rmdir()
    refused(override(directory, "jvmMain"), reason)
    refused(override("missing"), reason)
    for path in ("build/other", "generated/ui", "../outside"):
        (module / path).mkdir(parents=True)
        refused(override(path), reason)
    (module / "redirect").symlink_to(custom.parent, target_is_directory=True)
    refused(override("redirect/ui"), reason)
    link = custom / "files/link.txt"
    link.symlink_to("sample.txt")
    refused(override(directory), reason)
    link.unlink()
    refused(gradle_text + """def producer = tasks.register('produceUi') {
    outputs.dir('resources/ui')
    doLast { throw new GradleException('must not run') }
}
compose.resources {
    customDirectory('commonMain', producer.map { layout.projectDirectory.dir('resources/ui') })
}
""", reason)
    refused(override(directory) + """tasks.named('copyNonXmlValueResourcesForCommonMain') {
    originalResourcesDir.set(layout.projectDirectory.dir('elsewhere'))
}
""", "Compose Multiplatform resource preparation or packaging")

    # Import writes XDL only on a fresh migration. Keep the Gradle checkout
    # and its caches, but discard the fixture's previous generated XDL.
    script.write_text(override(directory))
    xdl.unlink()
    (root / "tandoor.xdl").unlink()
    write(custom, "files/sample.txt", "custom")
    generate_resources(root)
    result = tandoor(root, "import", "--offline")
    assert not result["gaps"], result
    shared = next(m for m in json.loads(model.read_text())["modules"] if m["path"] == ":shared")
    assert shared["kmp"]["composeResources"]["sourceDirectory"] == directory
    text = xdl.read_text()
    assert f'sourceDirectory "{directory}"' in text, text
    tandoor(root, "check", "--model", str(model))
    xdl.write_text(text.replace(directory, "resources/other"))
    error = tandoor(root, "check", "--model", str(model), ok=False)
    assert "Compose resource settings differ" in str(error), error
    xdl.write_text(text)

    def artifacts():
        expected = resources(next((module / "build/libs").glob("*.jar")))
        assert len(expected) == 2
        hashes = []
        for target, key, prefix in (("jvm", "jar", ""), ("android", "aar", "assets/")):
            path = Path(tandoor(root, "build", ":shared", "--target", target, "--locked")[key])
            assert resources(path, prefix) == expected, target
            hashes.append(hashlib.sha256(path.read_bytes()).digest())
        return hashes

    before = artifacts()
    write(custom, "files/sample.txt", "updated")
    write(custom, "values/strings.xml", '<resources><string name="hello">Updated!</string></resources>')
    generate_resources(root)
    edited = artifacts()
    assert all(a != b for a, b in zip(before, edited))
    subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
    shutil.rmtree(root / ".tandoor")
    assert artifacts() == edited
    print("Compose resource import, JVM and Android resource bytes, settings drift and unsupported inputs passed.")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-compose-import-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            if (root / "tandoor.xdl").is_file():
                subprocess.run([TANDOOR, "stop"], cwd=root)
