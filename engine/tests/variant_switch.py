"""The compilers stay when the variant changes, and nothing else does. Run with tandoor on PATH, a JDK and the Android SDK."""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
from tempfile import TemporaryDirectory
import time

ENV = {k: v for k, v in os.environ.items() if k not in ("CI", "TANDOOR_OUT")} | {"TANDOOR_CACHE": "off"}
KINDS = {"build": ["build", ":lib", "--json"], "debug": ["test", ":lib", "--json"],
         "release": ["test", ":lib", "--variant", "release", "--json"]}


def write(file, text):
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text)


def run(root, kind, *more, success=True):
    result = subprocess.run(["tandoor", *KINDS[kind], *more], cwd=root, env=ENV, stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


def pid(folder):
    return int((root / ".tandoor" / folder / "worker.pid").read_text())


def alive(process):
    try:
        os.kill(process, 0)
        return True
    except ProcessLookupError:
        return False


def outputs(at):
    return {str(f.relative_to(at)): f.read_bytes() for f in (at / ".tandoor").rglob("*")
            if f.suffix in (".class", ".jar") and ".kmp-edit" not in f.parts}


def same_as_clean():
    """Every variant's classes and jars are those of its own build in a fresh copy, by processes of its own."""
    with TemporaryDirectory() as other:
        clean = Path(other).resolve() / root.name
        shutil.copytree(root, clean, ignore=shutil.ignore_patterns(".tandoor"))
        for kind in KINDS:
            run(root, kind)
            run(clean, kind, "--once")
        ours, fresh = outputs(root), outputs(clean)
        assert ours.keys() == fresh.keys(), ours.keys() ^ fresh.keys()
        assert ours == fresh, [n for n in ours if ours[n] != fresh[n]]


with TemporaryDirectory() as directory:
    root = Path(directory).resolve() / "project"
    write(root / "tandoor.xdl", 'project {\n  name "switch"\n  tools { kotlin "2.3.0" }\n  repositories [:google, :mavenCentral]\n}\n')
    write(root / "ui/tandoor.xdl", 'androidLibrary { namespace "a.ui", compileSdk 36, minSdk 24 }\n')
    # A JVM library: `build` makes it on its own, `test` as a part of what the Android library is.
    lib = 'jvmLibrary {\n  java 17\n  testDependencies { unit { implementation ["junit:junit:4.13.2"] } }\n}\n'
    write(root / "lib/tandoor.xdl", lib)
    write(root / "ui/src/main/kotlin/Ui.kt", "package a.ui\nfun ui() = kind()\n")
    for kind in ("debug", "release"):
        write(root / f"ui/src/{kind}/kotlin/Kind.kt", f'package a.ui\nfun kind() = "{kind}"\n')
    source = root / "lib/src/main/kotlin/Lib.kt"
    write(source, 'package a\nfun lib() = "one"\n')
    write(root / "lib/src/test/kotlin/LibTest.kt", "package a\nclass LibTest { @org.junit.Test fun works() { check(lib().isNotEmpty()) } }\n")
    try:
        # Both write the lock, and another lock may want other compilers.
        run(root, "debug")
        run(root, "release")
        run(root, "build")
        first = pid("main")
        for n, kind in enumerate(("debug", "build", "release", "debug", "release", "build")):
            source.write_text(f'package a\nfun lib() = "edit {n}"\n')
            run(root, kind)
            folder = "main" if kind == "build" else kind
            # One process for all, and each folder names it for whoever comes after a crash.
            assert pid(folder) == first and alive(first), (kind, first)
            assert f"edit {n}".encode() in (root / ".tandoor" / folder / "lib/kotlin/a/LibKt.class").read_bytes(), kind
        same_as_clean()

        # An error in one variant is no error in the next, and a repaired file is built again.
        source.write_text("package a\nfun lib(): Int = true\n")
        for kind in KINDS:
            run(root, kind, success=False)
        source.write_text('package a\nfun lib() = "repaired"\n')
        same_as_clean()
        assert pid("main") == first

        # An interrupted build's list of steps next to our own compiler: nobody waits for that one to end.
        write(root / ".tandoor/debug/busy", ":lib kotlin\n")
        run(root, "build")
        start = time.monotonic()
        run(root, "debug")
        assert time.monotonic() - start < 4.5, "waited for a compiler that stays"
        # A folder that is gone, also that of the variant the compiler was started for.
        shutil.rmtree(root / ".tandoor/main")
        shutil.rmtree(root / ".tandoor/debug")
        same_as_clean()
        assert pid("main") == first

        # Compilers that ended, and a project with other libraries, get new ones.
        os.kill(first, signal.SIGKILL)
        source.write_text('package a\nfun lib() = "after a crash"\n')
        run(root, "release")
        second = pid("release")
        assert second != first and alive(second) and not alive(first)
        write(root / "lib/tandoor.xdl", lib.replace("java 17", "java 17\n  kotlinSerialization {}\n  dependencies { implementation [\"org.jetbrains.kotlinx:kotlinx-serialization-json:1.9.0\"] }"))
        run(root, "debug")
        same_as_clean()
        last = pid("main")
    finally:
        subprocess.run(["tandoor", "stop"], cwd=root, env=ENV, check=True)
    for _ in range(100):
        if not alive(last):
            break
        time.sleep(0.05)
    assert not alive(last), "the compilers outlived tandoor stop"
print("variant switch ok")
