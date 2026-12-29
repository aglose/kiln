"""Exercise the Element X reference checks without building the application."""
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import element_x


class ImportChecks(unittest.TestCase):
    def test_unresolved_or_accepted_gaps_are_not_success(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            pending = root / ".tandoor/import-pending"
            pending.parent.mkdir()
            for report in ({"variant": "debug", "gaps": []},
                           {"variant": element_x.VARIANT, "gaps": ["Paparazzi"]}):
                with self.assertRaisesRegex(AssertionError, "gap-free"):
                    element_x.compare(root, report)
            pending.touch()
            with self.assertRaisesRegex(AssertionError, "gap-free"):
                element_x.compare(root, {"variant": element_x.VARIANT, "gaps": []})


class ReferenceApks(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / "app/build/outputs/apk/fdroid/debug"
        self.out.mkdir(parents=True)
        self.offsets = {"arm64-v8a": 2, "armeabi-v7a": 1, "x86": 3, "x86_64": 4}
        model = {"modules": [{"path": ":app", "effective": {"applicationId": "sample"},
                              "android": {"versionCode": 100, "splits": {"abi": {"versionCodeOffsets": self.offsets}}},
                              "licensee": {"sha256": hashlib.sha256(b"[]").hexdigest()}}]}
        (self.root / ".tandoor").mkdir()
        (self.root / ".tandoor/gradle.json").write_text(json.dumps(model))
        for abi in [*self.offsets, "universal"]:
            self.apk(abi)

    def apk(self, abi, report=b"[]"):
        with ZipFile(self.out / (abi + ".apk"), "w") as z:
            for arch in self.offsets if abi == "universal" else [abi]:
                z.writestr(f"lib/{arch}/libsample.so", b"native")
            z.writestr("assets/licensee-artifacts.json", report)
            z.writestr("classes.dex", b"dex")

    def check(self):
        def badging(args, **kwargs):
            code = 100 + self.offsets.get(args[-1].stem, 0)
            return f"package: name='sample' versionCode='{code}'"

        with patch.dict(element_x.os.environ, ANDROID_HOME=str(self.root)), \
                patch.object(element_x.subprocess, "run") as run, \
                patch.object(element_x.subprocess, "check_output", side_effect=badging), patch("builtins.print"):
            element_x.reference_apks(self.root)
            self.assertEqual(run.call_count, 10)

    def test_complete_and_missing_split(self):
        self.check()
        (self.out / "x86.apk").unlink()
        with self.assertRaisesRegex(ValueError, "Missing splits"):
            self.check()

    def test_changed_license_or_version(self):
        self.apk("universal", b"changed")
        with self.assertRaisesRegex(ValueError, "Licensee"):
            self.check()
        self.apk("universal")
        self.offsets["x86"] = 12
        with self.assertRaisesRegex(ValueError, "invalid split"):
            self.check()
