#!/usr/bin/env python3
"""Exercise D8's Kotlin metadata limit and an explicitly selected compatible builder."""
from difflib import unified_diff
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write


def check(root):
    original = 'project { name "metadata", tools { kotlin "2.5.0", androidPlugin "9.3.3" } }'
    config = write(root, "tandoor.xdl", original)
    write(root, "app/tandoor.xdl", """androidApplication {
  namespace "example.metadata"
  applicationId "example.metadata"
  compileSdk 36
  minSdk 28
  targetSdk 36
}""")
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, "app/src/main/kotlin/Types.kt", "package example.metadata\nclass First\nclass Second\n")

    def build(version, *flags):
        report = tandoor(root, "build", ":app", "--locked", *flags)
        apk = Path(report["apk"])
        with ZipFile(apk) as package:
            dex = [package.read(n) for n in package.namelist() if n.endswith(".dex")]
        assert any(b"Lexample/metadata/First;" in d and b"Lexample/metadata/Second;" in d for d in dex)
        assert any(f'"version":"{version}"'.encode() in d and b"~~D8{" in d for d in dex)
        return hashlib.sha256(apk.read_bytes()).digest(), [w["message"] for w in report["warnings"]]

    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    baseline, warnings = build("9.3.28")
    hint = "D8 9.3.28 supports Kotlin metadata through 2.4.0 but found 2.5.0."
    assert sum(hint in w for w in warnings) == 1, warnings[:2]
    for name in ("First", "Second"):
        assert any("Unexpected error during rewriting of Kotlin metadata" in w and
                   f"example.metadata.{name}" in w for w in warnings), name

    # The AGP version stays pinned. Only the user-selected builder changes.
    config.write_text(original.replace("tools {", 'tools { androidBuilder "9.5.3",'))
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    updated, warnings = build("9.5.29")
    assert updated != baseline
    assert not any("metadata" in w.lower() for w in warnings), warnings[:2]
    subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
    shutil.rmtree(root / ".tandoor")
    assert build("9.5.29", "--offline")[0] == updated
    print("D8 metadata version diagnostic, explicit builder change and offline clean parity passed.")


def edits(root):
    """Cached and partial D8 work must report exactly the clean diagnostics."""
    tag = "metadata" + os.urandom(5).hex()
    write(root, "tandoor.xdl", 'project { name "edits", tools { kotlin "2.5.0" } }')
    write(root, f"{tag}/tandoor.xdl", """androidApplication {
  namespace "example.metadata"
  applicationId "example.metadata"
  compileSdk 36
  minSdk 28
  targetSdk 36
}""")
    write(root, f"{tag}/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, f"{tag}/src/main/java/Keep.java", f"package {tag}; public class Keep {{}}")
    # Make enough distinct classes for a local dex seed. Keep one Java
    # class when the last Kotlin class is removed so D8 still has a graph.
    stable = f"package {tag}\n" + "".join(f"class Stable{i}\n" for i in range(100))
    source = write(root, f"{tag}/src/main/kotlin/Types.kt", stable + "class Former")
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    os.environ["TANDOOR_CACHE"] = "off"

    def reset():
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")

    def build(mode="", offline=True):
        report = tandoor(root, "build", ":" + tag, "--locked", *(["--offline"] if offline else []))
        dex = [s["why"] for s in report["steps"] if s["step"] == f":{tag} dex"]
        if mode == "skip":
            assert not dex, dex
        else:
            assert len(dex) == 1 and mode in dex[0], (mode, dex)
        assert report["signed"]
        return hashlib.sha256(Path(report["apk"]).read_bytes()).digest(), report["warnings"]

    def same(actual, expected):
        assert actual[0] == expected[0], "signed APK differs"
        def messages(result):
            return [line for w in result[1] for line in w["message"].splitlines()]
        assert actual[1] == expected[1], "\n".join(list(unified_diff(
            messages(expected), messages(actual), lineterm=""))[:40])

    # The shared library store must replay the same warnings as the first conversion.
    cold = build(offline=False)
    assert any("supports Kotlin metadata through 2.4.0 but found 2.5.0." in w["message"] for w in cold[1])
    for name in ["Former", *(f"Stable{i}" for i in range(100))]:
        assert any(f"{tag}/{name}.class:" in w["message"] for w in cold[1]), name
    reset()
    os.environ["TANDOOR_CACHE"] = "on"
    initial = build()
    same(initial, cold)
    assert any("Former.class:" in w["message"] for w in initial[1])
    same(build("skip"), initial)
    reset()
    same(build("restored from the action cache"), initial)
    same(build("skip"), initial)
    results = []
    # Keep.java counts as one input. Cross the inline/worker boundary
    # from three to four and back by deleting only A. Use distinct states
    # so neither transition can be served by an exact cache entry.
    empty = f"package {tag}\n"
    two = empty + "class SmallA\nclass SmallB\n"
    three = two + "class SmallC\n"
    for text in (stable + "class Replacement", stable, two, three,
                 three.replace("class SmallA\n", ""), empty,
                 empty + "class LaterA\nclass LaterB\nclass LaterC\n"):
        source.write_text(text)
        actual = build()
        assert not any("Former.class:" in w["message"] for w in actual[1])
        assert any("Replacement.class:" in w["message"] for w in actual[1]) == ("Replacement" in text)
        for name in ("SmallA", "SmallB", "SmallC", "LaterA"):
            assert any(f"{name}.class:" in w["message"] for w in actual[1]) == (name in text), name
        if text == empty:
            # The stdlib still reports the metadata mismatch. No project class
            # or project-only hint may survive in the output or the dex record.
            assert any("kotlin-stdlib-" in w["message"] and "kotlin/ArrayIntrinsicsKt.class:" in w["message"] for w in actual[1])
            assert not any(f"{tag}/" in w["message"] and ".class:" in w["message"] for w in actual[1])
            state, = (root / ".tandoor").glob("*/state.json")
            assert not json.loads(state.read_text())["steps"][f":{tag} dex"].get("dex_warnings")
        same(build("skip"), actual)
        results.append((text, actual))
        if text == stable:
            # Undo and redo the removal of Replacement in this server. Both
            # merged results must keep the per-class warnings checked below
            # against cache-disabled clean builds.
            for revision, expected in results:
                source.write_text(revision)
                same(build("restored previous dex merge"), expected)
                same(build("skip"), expected)
    reset()
    source.write_text(stable + "class FromSeed")
    seeded = build("incremental dex from local seed")
    same(build("skip"), seeded)
    results.append((source.read_text(), seeded))
    reset()
    same(build("restored from the action cache"), seeded)
    same(build("skip"), seeded)
    for text, actual in results:
        reset()
        source.write_text(text)
        os.environ["TANDOOR_CACHE"] = "off"
        clean = build()
        same(clean, actual)
        if "class Replacement" in text:
            reset()
            same(build(), clean)
    print("D8 metadata matched clean APKs and warnings after skips, restores, replacement, removal and a seed.")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-d8-metadata-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
