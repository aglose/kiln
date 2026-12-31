"""Verify shared Compose edits after restarting the Android debug server."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write
from kmp_shared import BANNER, fixture


def android_restart(root):
    """The reference must survive a restart and reject a damaged lookup file."""
    banner = fixture(root, 2)
    # Local interface delegation needs the whole compiler for structural
    # changes. This still allows the independently checked string path.
    write(banner.parent, "Delegated.kt", """package sample
interface Render { fun render(): String }
class Delegated(delegate: Render) : Render by delegate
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
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    output = root / ".tandoor"
    # Each invocation must miss the exact action cache, even on a second run.
    prefix = os.urandom(6).hex()

    def build(index, fast=False):
        marker = f"{prefix}-{index}"
        banner.write_text(BANNER.replace("revision-000", marker))
        try:
            report = tandoor(root, "build", ":app", "--locked", *([] if index == 0 else ["--offline"]))
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        step, = [s for s in report["steps"] if s["step"].endswith(" kotlin")]
        assert ("KMP string edit" in step["why"]) == fast, step
        assert report["signed"]
        apk = Path(report["apk"])
        with ZipFile(apk) as z:
            assert any(marker.encode() in z.read(n) for n in z.namelist() if n.endswith(".dex"))
        return hashlib.sha256(apk.read_bytes()).hexdigest(), report["warnings"]

    os.environ["TANDOOR_CACHE"] = "on"
    expected = [build(0), build(1), build(2, fast=True), build(3, fast=True)]
    reference, = output.rglob(".kmp-edit")
    (reference / "names").write_bytes(b"damaged")
    expected.append(build(4))
    # Compare warnings for the same work. D8 can report Kotlin metadata
    # warnings for more classes on a clean build than on an edit.
    os.environ["TANDOOR_CACHE"] = "off"
    shutil.rmtree(output)
    for revision, (digest, warnings) in enumerate(expected):
        actual, notes = build(revision)
        assert actual == digest, ("whole compiler APK", revision, actual, digest)
        assert notes == warnings, ("edit warnings", revision, notes, warnings)
    for revision in (2, 3, 4):
        shutil.rmtree(output)
        actual, notes = build(revision)
        assert actual == expected[revision][0], ("clean APK", revision, actual, expected[revision][0])
        # The fixture changes only a literal. Fresh builds of these classes
        # must report the same diagnostics as the first fresh build.
        assert notes == expected[0][1], ("clean warnings", revision, notes, expected[0][1])
        print(f"Revision {revision} matched {actual}, {len(expected[revision][1])} edit and {len(notes)} clean warnings.")


if __name__ == "__main__":
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    with TemporaryDirectory(prefix="tandoor-kmp-restart-") as tmp:
        android_restart(Path(tmp).resolve())
