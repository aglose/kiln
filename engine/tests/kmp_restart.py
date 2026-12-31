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
        return hashlib.sha256(apk.read_bytes()).digest(), report["warnings"]

    os.environ["TANDOOR_CACHE"] = "on"
    build(0)
    build(1)
    expected = {2: build(2, fast=True), 3: build(3, fast=True)}
    reference, = output.rglob(".kmp-edit")
    (reference / "names").write_bytes(b"damaged")
    expected[4] = build(4)
    os.environ["TANDOOR_CACHE"] = "off"
    for revision, result in expected.items():
        shutil.rmtree(output)
        assert build(revision) == result, "restart differs from whole compile"


if __name__ == "__main__":
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    with TemporaryDirectory(prefix="tandoor-kmp-restart-") as tmp:
        android_restart(Path(tmp).resolve())
