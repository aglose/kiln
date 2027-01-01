#!/usr/bin/env python3
"""Check fresh shared string edits against the whole Kotlin/JVM compiler."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write
from kmp_shared import BANNER, digest, fixture


def library(root, value):
    # Prepare both versions before starting the Tandoor worker.
    src = write(root, "Value.java", 'package dep; public class Value { '
                f'public static final String NAME = "{value}"; }}')
    subprocess.run(["javac", "-proc:none", "-d", str(root), str(src)], check=True)
    target = root / f"{value}.jar"
    with ZipFile(target, "w") as jar:
        jar.write(root / "dep/Value.class", "dep/Value.class")
    return target


def without_metro(root):
    # The lock includes Metro for :shared. The snapshot of :peer must still
    # agree with the whole compiler when its own loader omits Metro.
    label = root / "peer/src/commonMain/kotlin/Label.kt"
    def build(value, fast=False):
        # Change a member while the top-level facade stays byte-identical.
        write(label.parent, label.name, f'''package sample
class Label {{ fun text(): String = "{value}" }}
fun label(): String = Label().text()
''')
        report = tandoor(root, "build", ":peer", "--target", "jvm", "--locked", "--offline")
        step, = [s for s in report["steps"] if s["step"].endswith(" kotlin")]
        assert ("KMP string edit" in step["why"]) == fast, step
        with ZipFile(report["jar"]) as jar:
            assert value.encode() in jar.read("sample/Label.class")
            assert "sample/LabelKt.class" in jar.namelist()
        state, = Path(os.environ.get("TANDOOR_OUT", root / ".tandoor")).glob("*/state.json")
        snapshot = Path(json.loads(state.read_text())["outs"][step["step"]]["snap"])
        return Path(report["jar"]).read_bytes(), snapshot.read_bytes()

    def reset():
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")

    reset()
    build("first")
    build("second")
    build("third", fast=True)
    result = build("fourth", fast=True)
    reset()
    assert build("fourth") == result
    reset()
    # Kotlin parses -Xfriend-paths as a comma-separated list.
    os.environ["TANDOOR_OUT"] = str(root / "out,with-comma")
    try:
        build("first")
        build("second")
        assert build("fourth") == result
    finally:
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        os.environ.pop("TANDOOR_OUT")


def initializer_edits(root):
    common = root / "peer/src/commonMain/kotlin"
    write(common, "Label.kt", 'package sample\nfun label() = title\n')
    prop = common / "Title.kt"

    def build(value, *, fast=False, undo=False):
        prop.write_text(f'package sample\nval title: Regex = Regex("{value}")\n')
        report = tandoor(root, "build", ":peer", "--target", "jvm", "--locked", "--offline")
        step, = [s for s in report["steps"] if s["step"].endswith(" kotlin")]
        # A file with only this property can be compiled alone in any case.
        assert ("KMP string edit" in step["why"] or "KMP declaration edit" in step["why"]) == fast, step
        assert (step["why"] == "restored previous Kotlin outputs") == undo, step
        with ZipFile(report["jar"]) as jar:
            assert value.encode() in jar.read("sample/TitleKt.class")
        return Path(report["jar"]).read_bytes()

    original = build("original")
    build("warmup", fast=True)
    assert build("original", undo=True) == original
    first = build("first", fast=True)
    assert build("original", undo=True) == original
    second = build("second", fast=True)
    assert build("first", undo=True) == first
    for value, expected in [("first", first), ("second", second)]:
        state, = (root / ".tandoor").glob("*/state.json")
        shutil.rmtree(state.parent)
        assert build(value) == expected

    # Even an unrelated platform file rules out the common-only path.
    write(root, "peer/src/jvmMain/kotlin/Platform.kt", "package sample\nclass Platform\n")
    build("mixed")
    build("mixed-next")
    build("mixed-last")


def check(root):
    banner = fixture(root, 3)
    write(root, "peer/tandoor.xdl", '''kmpLibrary {
  jvm { java 21 }
  serialization {}
  commonMain { implementation ["org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0"] }
}''')
    original = library(root, "first")
    updated = library(root, "later")
    jar_path = root / "shared/values.jar"
    shutil.copyfile(original, jar_path)
    config = root / "shared/tandoor.xdl"
    config.write_text(config.read_text().replace("implementation [",
                                                'implementation [{ files ["values.jar"] },'))
    source = BANNER.replace("= label()", "= label() + dep.Value.NAME")
    platform = root / "shared/src/jvmMain/kotlin/Platform.kt"
    platform.write_text(platform.read_text() + '\nfun onlyOnJvm() = "platform"\n')
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    command = ["build", ":shared", "--target", "jvm", "--locked"]
    output = root / ".tandoor"

    def build(marker, *, fast=False, offline=True, undo=False, dependency=None):
        banner.write_text(source.replace("revision-000", marker))
        report = tandoor(root, *command, *(["--offline"] if offline else []))
        step, = [s for s in report["steps"] if s["step"].endswith(" kotlin")]
        assert ("KMP string edit" in step["why"]) == fast, step
        assert ("restored previous Kotlin outputs" == step["why"]) == undo, step
        state, = output.glob("*/state.json")
        snapshot = Path(json.loads(state.read_text())["outs"][step["step"]]["snap"])
        names, = output.rglob("names")
        if dependency:
            with ZipFile(report["jar"]) as archive:
                assert dependency in archive.read("sample/BannerKt.class")
        return digest(Path(report["jar"]), "jvm", marker), snapshot.read_bytes(), names.read_bytes()

    def clean(marker, expected):
        # Removing the variant state clears the warm server's history, too.
        state, = output.glob("*/state.json")
        shutil.rmtree(state.parent)
        assert build(marker) == expected, f"clean build differs for {marker}"

    initial = build("revision-000", offline=False)
    warmup = build("copper-brown")
    first = build("autumn-brown", fast=True)
    second = build("bright-green", fast=True)
    assert len({r[0] for r in (initial, warmup, first, second)}) == 4
    assert first[2] == second[2] == warmup[2]
    assert build("autumn-brown", undo=True) == first
    assert build("bright-green", undo=True) == second

    # A damaged live output must never leak through an edit or its lookup data.
    names, = output.rglob("names")
    classes = names.parent / "kotlin/sample"
    (classes / "Screen0Kt.class").write_bytes(b"partial")
    stale = write(classes, "Stale.class", "partial")
    names.write_bytes(b"partial")
    repaired = build("forest-green", fast=True)
    assert not stale.exists() and repaired[2] == warmup[2]
    busy = names.parent / "compiling"
    busy.touch()
    build("spring-green")
    assert not busy.exists()
    for marker, result in (("autumn-brown", first), ("bright-green", second), ("forest-green", repaired)):
        clean(marker, result)

    # A retained session must release jar indexes when the class path changes,
    # even with the same path, length and modification time.
    build("sunset-green")
    build("meadow-green", fast=True, dependency=b"first")
    stamp = jar_path.stat()
    assert updated.stat().st_size == stamp.st_size
    shutil.copyfile(updated, jar_path)
    os.utime(jar_path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    changed = build("valley-green", dependency=b"later")
    clean("valley-green", changed)

    # The previous platform classes on the worker must not make this legal.
    build("winter-green")
    build("summer-green", fast=True)
    banner.write_text(source.replace('"revision-000"', "onlyOnJvm()"))
    error = tandoor(root, *command, "--offline", ok=False)
    assert "onlyOnJvm" in str(error) and "unresolved reference" in str(error).lower(), error
    banner.write_text(source.replace('"revision-000"', '"unfinished'))
    error = tandoor(root, *command, "--offline", ok=False)
    assert "syntax error" in str(error).lower(), error
    clean("golden-brown", build("golden-brown"))

    # Change the facade in a mixed Compose file. All other classes emitted
    # from that file must agree with the whole build, including nested types.
    source += '\nclass BannerStyle { data class Color(val name: String) }\n'
    build("silver-brown")
    mixed = build("orange-brown", fast=True)
    assert (classes / "BannerStyle.class").is_file()
    assert (classes / "BannerStyle$Color.class").is_file()
    clean("orange-brown", mixed)

    # A new literal can share a constant-pool entry with an existing one.
    # The isolated class then has different indices. Fall back to the whole
    # compiler, including its original module metadata and lookup records.
    def collide(value, *, fast=False):
        banner.write_text(BANNER.replace("revision-000", value) +
                          '\nfun other(a: String, b: String): String = a + "forest-brown" + b\n')
        result = tandoor(root, *command, "--offline")
        step, = [s for s in result["steps"] if s["step"].endswith(" kotlin")]
        assert ("KMP string edit" in step["why"]) == fast, step
        return digest(Path(result["jar"]), "jvm", value)

    collide("bright-white")
    collide("velvet-white", fast=True)
    duplicate = collide("forest-brown")
    state, = output.glob("*/state.json")
    shutil.rmtree(state.parent)
    assert collide("forest-brown") == duplicate

    # A literal in a const declaration can be copied into other class files.
    build("bright-brown")
    constant = write(banner.parent, "Color.kt", 'package sample\nconst val COLOR = "red"\n')
    write(banner.parent, "Use.kt", 'package sample\nfun color() = COLOR\n')
    build("coffee-brown")
    for value in ("tan", "sky"):
        constant.write_text(f'package sample\nconst val COLOR = "{value}"\n')
        report = tandoor(root, *command, "--offline")
        step, = [s for s in report["steps"] if s["step"].endswith(" kotlin")]
        assert "KMP string edit" not in step["why"], step
        with ZipFile(report["jar"]) as jar:
            assert value.encode() in jar.read("sample/UseKt.class")
    without_metro(root)
    initializer_edits(root)
    print("Shared JVM string edits, clean parity, recovery and full-compile fallbacks passed.")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    with TemporaryDirectory(prefix="tandoor-kmp-string-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
    # The Android server uses Kotlin 2.5's fragment metadata on structural edits.
    import sys
    subprocess.run([sys.executable, "-u", str(Path(__file__).with_name("kmp_fragments.py"))], check=True)
    subprocess.run([sys.executable, "-u", str(Path(__file__).with_name("kmp_fragment_metro.py"))], check=True)
    from kmp_restart import android_restart
    with TemporaryDirectory(prefix="tandoor-kmp-restart-") as tmp:
        android_restart(Path(tmp).resolve())
