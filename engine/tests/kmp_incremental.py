#!/usr/bin/env python3
"""Verify whole KMP compilation and bounded server history on both managed targets."""
import hashlib
from io import BytesIO
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write

COMMON = '''package sample
import androidx.compose.runtime.Composable

@Composable
expect fun heading(): String
expect fun platform(): String
@Composable fun label(): String = platform() + " common"
'''
GRAPH = '''package sample
import dev.zacsweers.metro.DependencyGraph
import dev.zacsweers.metro.Inject
import dev.zacsweers.metro.createGraph
import kotlinx.serialization.Serializable

@Serializable data class Item(val name: String)
@Inject class Service { val serializer = Item.serializer() }
@DependencyGraph interface Graph { val service: Service }
fun create() = createGraph<Graph>().service
'''


def check(root):
    write(root, "tandoor.xdl", 'project { name "incremental", tools { kotlin "2.5.0" } }')
    config = write(root, "shared/tandoor.xdl", '''kmpLibrary {
  jvm { java 21 }
  android { namespace "sample.shared", compileSdk 36, minSdk 28 }
  kotlin {
    compilerArguments [
      "-Xexpect-actual-classes",
      "-Xcompiler-plugin-order=org.jetbrains.kotlinx.serialization>androidx.compose.compiler.plugins.kotlin",
    ]
  }
  serialization {}
  compose {}
  metro { version "1.6.1" }
  customSourceSets [nonWebMain: { dependsOn ["commonMain"] }]
  commonMain {
    implementation [
      "org.jetbrains.compose.runtime:runtime:1.13.0",
      "org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0",
    ]
  }
  jvmMain { dependsOn ["commonMain", "nonWebMain"] }
  androidMain { dependsOn ["commonMain", "nonWebMain"] }
  compilerPlugins [
    {
      id "org.jetbrains.kotlin.powerassert"
      dep "org.jetbrains.kotlin:kotlin-power-assert-compiler-plugin-embeddable:2.5.0"
      testsOnly true
      options ["function=kotlin.test.assertTrue"]
    },
  ]
}''')
    common = write(root, "shared/src/commonMain/kotlin/Common.kt", COMMON)
    write(root, "shared/src/commonMain/kotlin/Graph.kt", GRAPH)
    write(root, "shared/src/nonWebMain/kotlin/Shared.kt", "package sample\nfun other() = platform()")
    targets = {"jvm": "jar", "android": "aar"}
    actual = {name: write(root, f"shared/src/{name}Main/kotlin/Platform.kt",
                          f'package sample\n@androidx.compose.runtime.Composable actual fun heading() = "hello"\nactual fun platform() = "{name}"\n') for name in targets}
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)

    def build(name, offline=True, ok=True):
        return tandoor(root, "build", ":shared", "--target", name, "--locked",
                    *(["--offline"] if offline else []), ok=ok)

    def product(name, *, offline=True, restored=False):
        report = build(name, offline)
        compile_steps = [s["why"] for s in report["steps"] if s["step"].endswith(" kotlin")]
        assert len(compile_steps) == 1, report["steps"]
        assert (compile_steps[0] == "restored previous Kotlin outputs") == restored, compile_steps
        archive = Path(report[targets[name]])
        jar = archive
        if name == "android":
            with ZipFile(archive) as aar:
                jar = BytesIO(aar.read("classes.jar"))
        with ZipFile(jar) as z:
            assert any("MetroFactory" in path for path in z.namelist()), z.namelist()
            assert "sample/Item$$serializer.class" in z.namelist()
        return hashlib.sha256(archive.read_bytes()).hexdigest()

    def clean(name):
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")
        return product(name)

    for name, source in actual.items():
        if (root / ".tandoor").exists():
            subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
            shutil.rmtree(root / ".tandoor")
        baseline = product(name, offline=False)
        # Plugin-bearing modules always compile whole targets. Preserve the
        # dependency lookups needed on the next build without building an IC graph.
        lookups, = (root / ".tandoor").rglob("names")
        assert lookups.stat().st_size and not (lookups.parent / "ic").exists()
        original_names = lookups.read_bytes()
        original = source.read_text()
        change = COMMON.replace(" common", " changed")
        common.write_text(change)
        edited = product(name)
        assert edited != baseline
        common.write_text(COMMON)
        assert product(name, restored=True) == baseline
        assert lookups.read_bytes() == original_names
        common.write_text(change)
        assert product(name, restored=True) == edited
        assert clean(name) == edited
        print(f"{name} common edit, undo, redo and offline clean parity passed.")

        update = original.rstrip() + ' + " updated"\n'
        source.write_text(update)
        platform = product(name)
        assert platform != edited
        source.write_text(original)
        assert product(name, restored=True) == edited
        source.write_text(update)
        assert product(name, restored=True) == platform
        assert clean(name) == platform
        print(f"{name} actual edit, undo, redo and offline clean parity passed.")

        source.write_text(original)
        common.write_text(COMMON)
        assert product(name) == baseline
        invalid = COMMON.replace("expect fun platform(): String", "expect fun platform(): Int")
        common.write_text(invalid)
        for _ in range(2):
            error = build(name, ok=False)
            assert "actual" in str(error).lower(), error
        # A failed compiler can leave partial outputs. The repair must replace
        # them and recover the exact lookup evidence from the successful build.
        stale = write(lookups.parent, "kotlin/sample/Stale.class", "partial")
        lookups.write_bytes(b"partial")
        common.write_text(COMMON)
        assert product(name, restored=True) == baseline
        assert not stale.exists() and lookups.read_bytes() == original_names
        print(f"{name} invalid expect/actual pair failed twice and undo restored the baseline.")

        common.write_text(invalid)
        build(name, ok=False)
        # A compiler interrupted while writing must still force a full rebuild.
        (lookups.parent / "compiling").touch()
        common.write_text(COMMON)
        assert product(name) == baseline

        common.write_text(invalid)
        build(name, ok=False)
        common.write_text(COMMON.replace(" common", " new repair"))
        repaired = product(name)
        assert repaired != baseline and clean(name) == repaired
        common.write_text(COMMON)
        assert product(name) == baseline
        print(f"{name} unseen repair compiled and matched a clean build.")

        # Introducing a class in an intermediate fragment changes the request.
        extra = write(root, "shared/src/nonWebMain/kotlin/Extra.kt", "package sample\nclass Extra")
        assert product(name) != baseline
        extra.unlink()
        assert product(name, restored=True) == baseline
        print(f"{name} source-set changes rebuilt with the updated class inventory.")

    # Activate the same plugin on production. Its previous results must never
    # enter or leave history while it can inspect files outside the request.
    config.write_text(config.read_text().replace("testsOnly true", "testsOnly false"))
    initial = product("android")
    common.write_text(change)
    assert product("android") != initial
    common.write_text(COMMON)
    assert product("android") == initial
    print("Active third-party compiler plugin excluded from history.")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    os.environ.pop("CI", None)
    with TemporaryDirectory(prefix="tandoor-kmp-ic-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
