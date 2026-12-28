#!/usr/bin/env python3
"""Compile a KotlinConf-style KLIB with JDK 21 and Kotlin/Native 2.5.0 on macOS."""
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write


def check(root):
    write(root, "tandoor.xdl", 'project { name "metro", tools { kotlin "2.5.0" } }')
    config = write(root, "app/shared/tandoor.xdl", '''kmpLibrary {
  iosSimulatorArm64 {}
  serialization {}
  compose {}
  metro { version "1.6.1" }
  commonMain {
    implementation [
      "org.jetbrains.compose.runtime:runtime:1.13.0",
      "org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0",
    ]
  }
}
''')
    source = write(root, "app/shared/src/commonMain/kotlin/Graph.kt", '''package example
import androidx.compose.runtime.Composable
import dev.zacsweers.metro.DependencyGraph
import dev.zacsweers.metro.Inject
import dev.zacsweers.metro.createGraph
import kotlinx.serialization.Serializable

@Serializable data class Item(val name: String)
@Inject class Service { val serializer = Item.serializer() }
@DependencyGraph interface Graph { val service: Service }
@Composable fun service() = createGraph<Graph>().service
''')
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    lock = root / "tandoor.lock"
    locked = lock.read_text()
    tool = "[tool metro]\ndev.zacsweers.metro:compiler:1.6.1\n"
    assert tool in locked
    assert "dev.zacsweers.metro:runtime-iossimulatorarm64:1.6.1" in locked

    def build(*extra, ok=True, offline=True):
        return tandoor(root, "build", ":app:shared", "--target", "iosSimulatorArm64",
                    "--klib", "--locked", *(["--offline"] if offline else []), *extra, ok=ok)

    def artifact(*extra, enabled=True, offline=True):
        result = build(*extra, offline=offline)
        assert result["steps"], result
        path = Path(result["klib"])
        # Without the plugin even createGraph() type-checks, but has no implementation.
        with ZipFile(path) as klib:
            ir = klib.read("default/ir/strings.knt")
            assert (b"MetroFactory" in ir) == enabled
        return path.read_bytes()

    first = artifact(offline=False)
    assert not build()["steps"]
    original = config.read_text()
    config.write_text(original.replace('version "1.6.1"', 'version "1.6.1", options ["enabled": "false"]'))
    disabled = artifact(enabled=False)
    shutil.rmtree(root / ".tandoor/iosSimulatorArm64")
    assert artifact("--once", enabled=False) == disabled
    config.write_text(original)
    assert artifact() == first

    graph = source.read_text()
    source.write_text(graph.replace("@Inject class", "class"))
    assert "Metro/MissingBinding" in str(build(ok=False))
    source.write_text(graph)
    assert artifact() == first
    shutil.rmtree(root / ".tandoor/iosSimulatorArm64")
    assert artifact("--once") == first
    lock.write_text(locked.replace(tool, ""))
    assert "tool metro" in str(build(ok=False))
    print("Native Metro generation, options, binding errors, lock checks and clean parity passed.")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-kmp-metro-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
