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
    def test_every_module_requires_gradle_order(self):
        with TemporaryDirectory() as directory:
            report = {"variant": element_x.VARIANT, "gaps": []}
            for difference in (":app@test", ":tests:detekt-rules@test"):
                with self.subTest(module=difference), self.assertRaisesRegex(AssertionError, difference):
                    element_x.compare(Path(directory), {**report, "order": [difference]})
            with self.assertRaisesRegex(AssertionError, "classpath order"):
                element_x.compare(Path(directory), report)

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


class PaparazziOrder(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.aars = {}
        self.lock = "[paparazzi :ui debug]\n:core\n:empty\ng:a:1\ng:b:1\n\n[files]\n"
        for name in ("a", "b"):
            aar = Path(tmp.name) / f"{name}.aar"
            self.aars[f"g:{name}:1"] = aar
            with ZipFile(aar, "w") as archive:
                archive.writestr("AndroidManifest.xml", f'<manifest package="lib.{name}"/>')
                archive.writestr("res/values/x.xml", "<resources/>")
                archive.writestr("assets/data", name)
            self.lock += f"library g:{name}:1 {aar.name} {hashlib.sha256(aar.read_bytes()).hexdigest()} google\n"
        self.projects = {f":{name}": {"dir": name, "kind": "androidLibrary", "android": {"namespace": name}}
                         for name in ("core", "empty")}
        self.module = {"path": ":ui", "dir": "ui", "android": {"namespace": "ui"}, "paparazzi": {
            "withoutSymbols": [":empty"], "packages": [":core", "g:a:1", "g:b:1"],
            "resources": [":core", ":empty", "g:a:1", "g:b:1"],
            "assets": [":core", ":empty", "g:a:1", "g:b:1"],
        }}
        self.config = {
            "resourcePackageNames": ["ui", "core", "lib.a", "lib.b"],
            "projectResourceDirs": ["src/main/res", "src/debug/res"],
            "moduleResourceDirs": [f"../{n}/build/intermediates/packaged_res/debug/out" for n in ("core", "empty")],
            "projectAssetDirs": ["src/main/assets", "src/debug/assets"] + [
                f"../{n}/build/intermediates/assets/debug/out" for n in ("core", "empty")],
            "aarExplodedDirs": [f"cache/hash/transformed/{n}/res" for n in ("a", "b")],
            "aarAssetDirs": [f"cache/hash/transformed/{n}/assets" for n in ("a", "b")],
        }

    def check(self):
        element_x.verify_paparazzi_order(self.module, self.projects, self.lock, self.aars, self.config)

    def test_transform_paths_are_machine_specific(self):
        self.config["aarExplodedDirs"] = [
            f"/home/runner/work/_temp/element-gradle/caches/9.9.4/transforms/{key}/transformed/{name}/res"
            for key, name in [("ffff", "a"), ("0000", "b")]
        ]
        self.check()

    def test_same_counts_different_order(self):
        self.check()
        for field, entries in self.config.items():
            with self.subTest(field=field), patch.dict(self.config, {field: entries[:-2] + entries[-2:][::-1]}):
                with self.assertRaises(AssertionError):
                    self.check()

    def test_lock_and_model_must_agree(self):
        self.module["paparazzi"]["resources"].reverse()
        with self.assertRaisesRegex(AssertionError, "resources"):
            self.check()
        self.module["paparazzi"]["resources"].reverse()
        self.lock = self.lock.replace("g:a:1\ng:b:1", "g:b:1\ng:a:1")
        with self.assertRaisesRegex(AssertionError, "packages"):
            self.check()

    def test_changed_cached_archive(self):
        self.aars["g:a:1"].write_bytes(b"changed")
        with self.assertRaisesRegex(AssertionError, "g:a:1"):
            self.check()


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
