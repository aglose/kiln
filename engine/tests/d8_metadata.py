#!/usr/bin/env python3
"""Exercise D8's Kotlin metadata limit and an explicitly selected compatible builder."""
import hashlib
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


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-d8-metadata-") as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
