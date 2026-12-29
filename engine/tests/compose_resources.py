#!/usr/bin/env python3
"""Compose Multiplatform resources in a KMP library and its Android consumer."""
from base64 import b64encode
import hashlib
from io import BytesIO
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write


PREFIX = "composeResources/sample.generated.resources/"
ICON = '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>'
STRINGS = """<resources>
  <string name="title">Hello</string>
  <plurals name="items"><item quantity="one">One</item><item quantity="other">Many</item></plurals>
  <string-array name="colors"><item>Red</item><item>Blue</item></string-array>
</resources>"""
GERMAN = '<resources><string name="title">Hallo</string></resources>'


def fixture(root):
    write(root, "tandoor.xdl", 'project { name "resources", tools { kotlin "2.5.0" } }')
    write(root, "shared/tandoor.xdl", """kmpLibrary {
  jvm { java 21 }
  android { namespace "sample.shared", compileSdk 36, minSdk 28 }
  compose {}
  composeResources { packageOfResClass "sample.generated.resources", nameOfResClass "UiRes", publicResClass true }
  commonMain {
    api ["org.jetbrains.compose.components:components-resources:1.13.0"]
    implementation ["org.jetbrains.compose.runtime:runtime:1.13.0"]
  }
  jvmTest { implementation ["org.jetbrains.kotlin:kotlin-test", "org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0"] }
}""")
    write(root, "shared/src/commonMain/kotlin/Labels.kt", """package sample
import sample.generated.resources.*
fun title() = UiRes.string.title
fun colors() = UiRes.array.colors
fun countLabel() = UiRes.plurals.items
""")
    write(root, "shared/src/jvmTest/kotlin/ResourcesTest.kt", """package sample
import java.io.File
import kotlin.test.*
import kotlinx.coroutines.runBlocking
import sample.generated.resources.*

class ResourcesTest {
    @Test fun resources() = runBlocking {
        val src = File("src/commonMain/composeResources")
        val path = "files/nested/message.txt"
        assertEquals(src.resolve(path).readText(), UiRes.readBytes(path).decodeToString())
        assertTrue(UiRes.getUri(path).endsWith(path))
        assertEquals(title(), UiRes.allStringResources["title"])
        assertEquals(colors(), UiRes.allStringArrayResources["colors"])
        assertEquals(countLabel(), UiRes.allPluralStringResources["items"])
        val icons = src.resolve("drawable").listFiles()!!.map { it.nameWithoutExtension }.toSet()
        assertEquals(icons, UiRes.allDrawableResources.keys)
    }
}
""")
    write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 28
  targetSdk 36
  dependencies { implementation [:projects.shared] }
}""")
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, "app/src/main/kotlin/Use.kt", """package sample.app
import sample.generated.resources.*
fun usesPublicApi() = sample.title() == UiRes.string.title && UiRes.allDrawableResources.isNotEmpty()
""")
    src = root / "shared/src/commonMain/composeResources"
    strings = write(src, "values/strings.xml", STRINGS)
    german = write(src, "values-de/strings.xml", GERMAN)
    badge = write(src, "drawable/badge.svg", ICON)
    message = write(src, "files/nested/message.txt", "alpha")
    return strings, german, badge, message


def expected(title="Hello", message="alpha", renamed=False):
    files = {
        "files/nested/message.txt": message.encode(),
        "drawable/mark.svg" if renamed else "drawable/badge.svg": ICON.encode(),
        "values/strings.commonMain.cvr": (
            b"version:0\nplurals|items|ONE:T25l,OTHER:TWFueQ==\n"
            b"string-array|colors|UmVk,Qmx1ZQ==\nstring|title|" + b64encode(title.encode()) + b"\n"
        ),
    }
    if not renamed:
        files["values-de/strings.commonMain.cvr"] = b"version:0\nstring|title|SGFsbG8=\n"
    return files


def artifacts(root, files, *, offline=True, warm=False):
    hashes = {}
    flags = ["--locked"] + (["--offline"] if offline else [])
    # Build the consumer first so a library build cannot mask stale APK assets.
    for kind, args in [("apk", [":app"]), ("jar", [":shared", "--target", "jvm"]),
                       ("aar", [":shared", "--target", "android"])]:
        result = tandoor(root, "build", *args, *flags)
        if warm:
            assert not result["steps"], (kind, result["steps"])
        path = root / result[kind]
        prefix = PREFIX if kind == "jar" else "assets/" + PREFIX
        with ZipFile(path) as archive:
            names = sorted(n for n in archive.namelist() if n.startswith(prefix) and not n.endswith("/"))
            assert names == sorted(prefix + name for name in files), (kind, names)
            for name, data in files.items():
                assert archive.read(prefix + name) == data, (kind, name)
            if kind == "aar":
                with ZipFile(BytesIO(archive.read("classes.jar"))) as classes:
                    assert not any(n.startswith(PREFIX) for n in classes.namelist())
        hashes[kind] = hashlib.sha256(path.read_bytes()).hexdigest()
    return hashes


def check(root):
    strings, german, badge, message = fixture(root)
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    baseline = artifacts(root, expected(), offline=False)
    test = ["test", ":shared", "--target", "jvm", "--locked"]
    result = tandoor(root, *test)
    assert result["passed"] == 1 and result["failed"] == 0, result
    assert artifacts(root, expected(), warm=True) == baseline

    def parity(case, files):
        incremental = artifacts(root, files)
        result = tandoor(root, *test, "--offline")
        assert result["passed"] == 1 and result["failed"] == 0, result
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")
        clean = artifacts(root, files)
        assert incremental == clean, (case, incremental, clean)
        print("  byte parity for", case)
        return incremental

    message.write_text("bravo")
    parity("same-size file edit", expected(message="bravo"))
    strings.write_text(STRINGS.replace("Hello", "World"))
    parity("same-size string edit", expected("World", "bravo"))
    german.unlink()
    mark = badge.rename(badge.with_name("mark.svg"))
    parity("locale removal and drawable rename", expected("World", "bravo", renamed=True))
    mark.rename(badge)
    german.write_text(GERMAN)
    strings.write_text(STRINGS)
    message.write_text("alpha")
    assert parity("undo", expected()) == baseline

    # Move the entire commonMain input without leaving a default tree behind.
    shared = root / "shared"
    old = "src/commonMain/composeResources"
    custom = "art/shared"
    (shared / "art").mkdir()
    relocated = (shared / old).rename(shared / custom)
    xdl = shared / "tandoor.xdl"
    xdl.write_text(xdl.read_text().replace(
        "composeResources {", f'composeResources {{ sourceDirectory "{custom}",', 1))
    test_file = shared / "src/jvmTest/kotlin/ResourcesTest.kt"
    test_file.write_text(test_file.read_text().replace(old, custom))
    artifacts(root, expected())
    (relocated / "files/nested/message.txt").write_text("delta")
    parity("same-size edit under relocated commonMain", expected(message="delta"))


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-compose-resources-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
    print("Compose resource checks passed")
