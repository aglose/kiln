#!/usr/bin/env python3
"""Verify that plain platform and common-only edits compile just the changed KMP sources."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import statistics
import subprocess
from tempfile import TemporaryDirectory
import time

from kmp import TANDOOR, tandoor, write


def check(root, target, benchmark, common_only):
    write(root, "tandoor.xdl", 'project { name "leaf", tools { kotlin "2.5.0" } }')
    # Cover both the two-set compiler arguments and explicit fragment DAGs.
    config = ('jvm { java 21 }' if target == "jvm" else
              'android { namespace "demo.leaf", compileSdk 36, minSdk 28 }')
    if target == "android" and not common_only:
        config += '''
  customSourceSets [sharedMain: { dependsOn ["commonMain"] }]
  androidMain { dependsOn ["commonMain", "sharedMain"] }'''
    write(root, "lib/tandoor.xdl", f"kmpLibrary {{\n  {config}\n}}")
    common = write(root, "lib/src/commonMain/kotlin/Common.kt",
                   'package sample\nfun shared() = "shared"' if common_only else
                   'package sample\nexpect fun platform(): String\nfun shared() = platform()')
    if target == "android" and not common_only:
        common = write(root, "lib/src/sharedMain/kotlin/Shared.kt",
                       'package sample\nfun inherited() = shared()')
    platform = root / f"lib/src/{target}Main/kotlin/Platform.kt"
    editable = common.parent if common_only else platform.parent
    if not common_only:
        write(platform.parent, platform.name, 'package sample\nactual fun platform() = "device"')
    edit = write(editable, "Edit.kt", 'package sample\nfun value() = shared() + "original"')
    write(editable, "Caller.kt", 'package sample\nfun caller() = value()')
    write(editable, "Control.kt", 'package sample\nclass Control')
    if benchmark:
        for i in range(120):
            write(editable, f"Row{i}.kt", f'package sample\ndata class Row{i}(val id: Int, val text: String)')
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)

    def build(mode=None, offline=True, error=None, times=None):
        start = time.monotonic()
        result = tandoor(root, "build", ":lib", "--target", target, "--locked",
                      *(["--offline"] if offline else []), ok=error is None)
        if times is not None:
            times.append(time.monotonic() - start)
        if error:
            assert error in str(result).lower(), result
            return
        step, = [s for s in result["steps"] if s["step"].endswith(" kotlin")]
        if mode is not None:
            assert mode in step["why"], step
        print(target, step["why"], f'{step["seconds"]:.3f}s')
        return hashlib.sha256(Path(result["jar" if target == "jvm" else "aar"]).read_bytes()).digest()

    def clean(expected):
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")
        assert build() == expected, f"{target} incremental and clean archives differ"

    def stamp(name):
        path, = (root / ".tandoor").rglob(name)
        s = path.stat()
        return s.st_ino, s.st_mtime_ns

    partial = "KMP common-only changes" if common_only else "KMP platform-only changes"
    full = "full compilation for Kotlin Multiplatform"
    initial = build(offline=False)
    if benchmark:
        times = []
        seen = {initial}
        for i in range(7):
            old = stamp("Control.class")
            edit.write_text(f'package sample\nfun value() = shared() + "edited {i}"')
            result = build(times=times if i else None)
            assert result not in seen
            seen.add(result)
            elapsed = f"{times[-1]:.3f}s" if i else "warmup"
            print(f"{elapsed} untouched={old == stamp('Control.class')} sha256={result.hex()}")
        clean(result)
        print(f"{target} median {statistics.median(times):.3f}s over six edits, final clean parity passed")
        return
    untouched = stamp("Control.class")
    previous = stamp("EditKt.class")
    before = edit.read_text()
    after = before.replace("original", "edited")
    edit.write_text(after)
    changed = build(partial)
    assert changed != initial and stamp("EditKt.class") != previous
    assert stamp("Control.class") == untouched, "compiler rewrote an unrelated class"
    # Only the complete baseline is safe to use as a history entry.
    edit.write_text(before)
    assert build("restored previous Kotlin outputs") == initial
    edit.write_text(after)
    assert build(partial) == changed
    clean(changed)

    # Kotlin has to recompile the unchanged caller of a function that changes type.
    caller = stamp("CallerKt.class")
    edit.write_text('package sample\nfun value() = 42')
    abi = build(partial)
    assert abi != changed and stamp("CallerKt.class") != caller
    clean(abi)

    if common_only:
        # A file can stop contributing package parts without moving. Check
        # the module metadata as well as the class inventory in the archive.
        common.write_text('package other\nclass Moved')
        moved = build(partial)
        assert moved != abi
        clean(moved)
        # Adding even one platform source must fence off the previous common
        # compilation. The common caller cannot see this class on a clean build.
        write(platform.parent, platform.name, 'package sample\nfun leafOnly() = 1')
        mixed = build(full)
        assert mixed != moved
        edit.write_text('package sample\nfun value() = leafOnly()')
        build(error="leafonly")
        edit.write_text('package sample\nfun value() = 43')
        clean(build())
        return

    common.write_text(common.read_text() + '\nfun added() = 9')
    shared = build(full)
    assert shared != abi
    platform.write_text('package sample\nactual fun platform() = 3')
    build(error="actual")
    platform.write_text('package sample\nactual fun platform() = "repaired"')
    repaired = build()
    assert repaired != shared

    # An incomplete cache, lookup index or class tree must force a full build.
    for value, file in enumerate(("last-build.bin", "names", "Control.class"), 43):
        lost, = (root / ".tandoor").rglob(file)
        lost.unlink()
        edit.write_text(f'package sample\nfun value() = {value}')
        recovered = build(full)
        assert recovered != repaired and lost.is_file()
    clean(recovered)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=["jvm", "android"])
    parser.add_argument("--benchmark", action="store_true", help="time six fresh edits alongside 120 classes")
    parser.add_argument("--common-only", action="store_true", help="use only commonMain Kotlin files")
    args = parser.parse_args()
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    os.environ.pop("CI", None)
    for name in ([args.target] if args.target else ["jvm", "android"]):
        with TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            try:
                check(root, name, args.benchmark, args.common_only)
            finally:
                subprocess.run([TANDOOR, "stop"], cwd=root)
    if not (args.target or args.benchmark or args.common_only):
        # Cover both kinds of action restore and transitions in host test compilations.
        import sys
        for script in ("kmp_restore.py", "kmp_host_tests.py"):
            subprocess.run([sys.executable, "-u", str(Path(__file__).with_name(script))], check=True)
