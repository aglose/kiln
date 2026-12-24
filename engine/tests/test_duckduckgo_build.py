"""The pinned migration must not silently discard a task or generated output."""
import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import duckduckgo_build as fixture


SCRIPT = """def getConfigPatchFiles() {
    return ""
}

android {
    // preserve settings
}
tasks.register('copyConfigPatches') { }
"""


class Migration(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.module = Path(directory.name)
        self.script = self.module / "build.gradle"
        self.script.write_text(SCRIPT)
        self.assets = self.module / "src/main/assets"
        self.output = self.module / "build/generated/assets/configPatches"
        digest = patch.object(fixture, "SCRIPT_SHA", hashlib.sha256(SCRIPT.encode()).hexdigest())
        digest.start()
        self.addCleanup(digest.stop)

    def test_disabled(self):
        fixture.snapshot(self.module, {})
        self.assertFalse(self.assets.exists())
        self.assertIn("preserve settings", self.script.read_text())
        self.assertNotIn("tasks.register", self.script.read_text())

    def test_preserve_order_and_bytes(self):
        self.output.mkdir(parents=True)
        for name, content in reversed(list(fixture.PATCHES.items())):
            (self.output / name).write_bytes(content)
        fixture.snapshot(self.module, fixture.PATCHES)
        self.assertFalse(self.output.exists())
        self.assertEqual({p.name: p.read_bytes() for p in self.assets.iterdir()}, fixture.PATCHES)
        script = self.script.read_text()
        self.assertLess(script.index("second.json"), script.index("first.json"))

    def test_changed_task(self):
        changed = SCRIPT + "tasks.register('other') {}"
        self.script.write_text(changed)
        with self.assertRaisesRegex(ValueError, "changed"):
            fixture.snapshot(self.module, {})
        self.assertEqual(self.script.read_text(), changed)

    def test_unexpected_files_and_missing_or_changed_output(self):
        self.output.mkdir(parents=True)
        (self.output / "a.json").write_bytes(b"{}")
        for expected in ({}, {"b.json": b"{}"}, {"a.json": b"[]"}):
            with self.assertRaisesRegex(ValueError, "Unexpected"):
                fixture.snapshot(self.module, expected)
        self.assets.mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "Unexpected"):
            fixture.snapshot(self.module, {"a.json": b"{}"})
        self.assertEqual(self.script.read_text(), SCRIPT)
