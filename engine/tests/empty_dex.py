"""Exercise a module that has no D8 graph until it gets its first class."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory


def build(root):
    report = json.loads(subprocess.check_output(["tandoor", "build", "--json"], cwd=root))
    apk = hashlib.sha256(Path(report["apk"]).read_bytes()).digest()
    return apk, [step["step"] for step in report["steps"]]


with TemporaryDirectory() as directory:
    root = Path(directory) / "example"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".tandoor", "tandoor.lock"))
    lib = root / "empty"
    lib.mkdir()
    (lib / "tandoor.xdl").write_text('androidLibrary { namespace "tandoor.example.empty" }\n')
    app = root / "app/tandoor.xdl"
    app.write_text(app.read_text().replace(":projects.greeting,", ":projects.empty, :projects.greeting,"))
    try:
        clean, steps = build(root)
        assert ":empty dex" in steps, steps
        again, steps = build(root)
        assert ":empty dex" not in steps and again == clean, steps

        marker = lib / "src/main/java/Marker.java"
        marker.parent.mkdir(parents=True)
        marker.write_text("package tandoor.example.empty; public class Marker {}")
        added, steps = build(root)
        assert ":empty dex" in steps and added != clean, steps

        marker.unlink()
        removed, steps = build(root)
        assert ":empty dex" in steps and removed == clean, steps
        again, steps = build(root)
        assert ":empty dex" not in steps and again == clean, steps
    finally:
        subprocess.run(["tandoor", "stop"], cwd=root, check=True)
