#!/usr/bin/env python3
"""Check the saved classes of the compiler: an idle server makes them without touching the project, a new server uses them,
and the classes that it compiles are those of a server without them, also when the archive is damaged."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

TANDOOR = os.environ.get("TANDOOR") or str(Path(__file__).resolve().parents[1] / "target/release/tandoor")
ROOT = """project {
  name "archive"
  tools { kotlin "2.5.0" }
  repositories [:mavenCentral]
}
"""
LIBRARY = """jvmLibrary {
  java 17
  kotlinSerialization {}
  dependencies { implementation ["org.jetbrains.kotlinx:kotlinx-serialization-json:1.12.0"] }
}
"""
SOURCE = """package sample

import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

@Serializable
data class Item{n}(val name: String, val next: List<Item{n}> = emptyList())

fun text{n}(item: Item{n}): String = Json.encodeToString(item) + "{marker}"
"""


def tree(folder):
    return {f.relative_to(folder).as_posix(): hashlib.sha256(f.read_bytes()).hexdigest()
            for f in sorted(folder.rglob("*")) if f.is_file()}


def archives(store):
    return [d for d in store.glob("cds/*") if not d.name.startswith("new-")]


def check(temp):
    root, store = temp / "project", temp / "store"
    env = dict(os.environ, TANDOOR_STORE=str(store), TANDOOR_CACHE="off")
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_JAVA_OPTIONS"):
        env.pop(name, None)
    sources = root / "lib/src/main/kotlin/sample"
    sources.mkdir(parents=True)
    (root / "tandoor.xdl").write_text(ROOT)
    (root / "lib/tandoor.xdl").write_text(LIBRARY)

    def run(*args, **more):
        subprocess.run([TANDOOR, *args], cwd=root, env=dict(env, **more), check=True, stdout=subprocess.DEVNULL)

    def write(marker):
        for n in range(4):
            (sources / f"Item{n}.kt").write_text(SOURCE.format(n=n, marker=marker if n == 0 else "same"))

    def build(**more):
        run("build", ":lib", "--locked", **more)
        return tree(root / ".tandoor/main/lib/kotlin")

    def options():
        """Those of the JVM with the compilers of this project."""
        mark = f"-Didea.home.path={root}/"
        lines = subprocess.check_output(["ps", "-axww", "-o", "command="], text=True).splitlines()
        line, = [x for x in lines if mark in x and "tandoor.Worker" in x]
        return line

    write("first")
    run("lock")
    try:
        first = build()
        assert "SharedArchiveFile" not in options()
        before, end = tree(root), time.monotonic() + 180
        while not archives(store):
            assert time.monotonic() < end, "an idle server made no archive"
            time.sleep(1)
        archive, = archives(store)
        assert sorted(f.name for f in archive.iterdir()) == ["classes.jsa", "classes.size", "classes.txt", "used"]
        assert "org.jetbrains.kotlin." in (archive / "classes.txt").read_text()
        time.sleep(1)
        assert not list(store.glob("cds/new-*")), "the folder of the other compilation is still there"
        assert tree(root) == before, "making the archive changed the project"

        # The same edit with the archive, with a damaged one, and in a new project without any.
        write("second")
        run("stop")
        second = build()
        assert str(archive / "classes.jsa") in options() and second != first
        file = archive / "classes.jsa"
        whole = file.read_bytes()
        for damaged in (whole[:len(whole) // 2], b"no archive", b""):
            file.unlink()
            file.write_bytes(damaged)
            run("stop")
            shutil.rmtree(root / ".tandoor")
            assert build() == second
        run("stop")
        shutil.rmtree(root / ".tandoor")
        assert build(TANDOOR_JAVA_OPTIONS="-Xshare:off") == second
        assert "SharedArchiveFile" not in options()
    finally:
        run("stop")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="class-archive-") as folder:
        check(Path(folder).resolve())
    print("the saved classes of the compiler: ok", file=sys.stderr)
