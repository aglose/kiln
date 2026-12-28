import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class Migration(unittest.TestCase):
    def test_round_trip_and_collision(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def stage():
                subprocess.run(["git", "add", "-A"], cwd=root, check=True)
            def migrate(*args):
                return subprocess.run([sys.executable, ROOT / "scripts/migrate-kiln.py", *args],
                                      cwd=root, capture_output=True).returncode
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            paths = ["kiln.xdl", "kiln.lock", "a b/kiln.xdl"]
            for name in paths:
                path = root / name
                path.parent.mkdir(exist_ok=True)
                path.write_text(name)
            stage()
            self.assertEqual(migrate(), 0)
            collision = root / "tandoor.lock"
            collision.write_text("existing")
            self.assertNotEqual(migrate("--apply"), 0)
            self.assertEqual(collision.read_text(), "existing")
            collision.unlink()
            self.assertEqual(migrate("--apply"), 0)
            for name in paths:
                self.assertEqual((root / name.replace("kiln", "tandoor")).read_text(), name)
            stage()
            self.assertEqual(migrate("--apply", "--reverse"), 0)
            for name in paths:
                self.assertEqual((root / name).read_text(), name)
