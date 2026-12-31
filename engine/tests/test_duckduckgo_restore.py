import hashlib
import json
import os
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import duckduckgo_fresh as fresh
import duckduckgo_restore as race


class DependencyRestore(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = root = Path(tmp.name).resolve()
        self.report = root / "restored.json"
        self.now = 0
        self.warnings = []
        self.differences = []
        self.rebuild = False
        self.contents = b"same"

        def mock(context):
            self.addCleanup(context.stop)
            context.start()

        mock(patch.dict(os.environ, JAVA_HOME="/jdk", ANDROID_HOME=str(root / "sdk"),
                        GITHUB_STEP_SUMMARY=str(root / "summary")))
        mock(patch.object(fresh.time, "monotonic", lambda: self.now))
        mock(patch.object(fresh.subprocess, "run"))
        mock(patch.object(fresh, "install_sdk", lambda *_: self.advance(3)))
        mock(patch.object(fresh, "install_engine", lambda *_: self.advance(2)))
        mock(patch.object(fresh, "settle"))
        mock(patch.object(race, "settle"))
        mock(patch.object(fresh.cold, "build", self.build))
        mock(patch.object(fresh.ci, "verify", return_value="identity"))
        mock(patch.object(fresh.ci, "compare", return_value=dict(differences=self.differences)))
        mock(patch.object(fresh.ddg, "verify_apk"))
        mock(patch("builtins.print"))

        (root / "debug.keystore").write_text("test")
        (root / "original").mkdir()
        (root / "migrated").mkdir()
        lock = root / "migrated/tandoor.lock"
        lock.write_text("locked")
        reference = dict(sha256=hashlib.sha256(self.contents).hexdigest(), warning_count=0,
                         warning_digest=hashlib.sha256(b"[]").hexdigest())
        self.report.write_text(json.dumps(dict(runs=[], comparisons=[], image_packages=[], setting="C1",
                                               reference=reference, lock_sha256=fresh.ci.sha(lock))))
        for path in ["gradle/gradle/caches/modules-2/files-2.1/g/a/v/key/lib.jar",
                     "gradle/gradle/caches/build-cache-1/outputs", "gradle/gradle/gradle.properties",
                     "tandoor/store/files/key/lib.jar", "tandoor/store/dex/key/classes.dex",
                     "tandoor/store/actions/state", "tandoor/home/.android/debug.keystore"]:
            file = root / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.touch()
        for tool in ["gradle", "tandoor"]:
            race.seed(root, tool)
            shutil.rmtree(root / tool)
        shutil.copytree(root / "cache", root / "archives")
        race.run(root, self.report, "clear", None)

    def advance(self, seconds):
        self.now += seconds

    def build(self, project, env, args):
        if args[0] == "./gradlew":
            self.assertIn("--no-build-cache", args)
            apk = project / "app/build/outputs/apk/playDebug/app.apk"
            apk.parent.mkdir(parents=True)
            stdout = "> Task :app:assemblePlayDebug"
            elapsed = 100
        else:
            self.assertEqual(env["TANDOOR_CACHE"], "off")
            apk = project / "app.apk"
            steps = [dict(step=":app apk", start=0, seconds=1, why="first time")]
            if self.rebuild:
                steps.append(dict(steps[0], step="lib dex"))
            stdout = json.dumps(dict(ok=True, signed=True, settings=dict(threads=4, heap="6g"),
                                     apk=apk.name, libraryDexKeys=["key"], steps=steps, warnings=self.warnings))
            elapsed = 10
        apk.write_bytes(self.contents)
        self.advance(elapsed)
        return stdout, dict(build=elapsed)

    def turns(self):
        for pair, tool in [(1, "gradle"), (1, "tandoor"), (2, "tandoor"), (2, "gradle")]:
            os.environ.update(ARM=tool, PAIR=str(pair))
            race.run(self.root, self.report, "begin", None)
            shutil.copytree(self.root / "archives" / tool, self.root / "cache" / tool)
            self.advance(7)
            race.run(self.root, self.report, "finish", "fixture")
        return json.loads(self.report.read_text())

    def test_transfer_and_deployment_are_timed_and_only_dependencies_survive(self):
        paths = {p.name for p in (self.root / "archives").rglob("*") if p.is_file()}
        self.assertEqual(paths, {"lib.jar", "classes.dex"})
        result = self.turns()
        self.assertTrue(result["verified"])
        self.assertEqual([r["restore"] for r in result["runs"]], [7] * 4)
        self.assertEqual([r["seconds"] for r in result["runs"]], [110, 22, 22, 110])
        self.assertEqual(result["runs"][1]["cached"]["dex"], dict(restored=1, new=0))
        self.assertTrue(result["seconds"]["target_met"])

    def test_resource_difference_holds_score(self):
        self.differences.append("extra space")
        result = self.turns()
        self.assertFalse(result["verified"])
        self.assertFalse(result["seconds"]["target_met"])

    def test_preserve_both_pairs_on_warning_difference(self):
        self.warnings.append({"message": "different"})
        with self.assertRaisesRegex(ValueError, "Diagnostics differ"):
            self.turns()
        result = json.loads(self.report.read_text())
        self.assertEqual(len(result["diagnostic_mismatches"]), 2)
        self.assertEqual(len(result["runs"]), 4)
        self.assertFalse(result["build"]["target_met"])

    def test_missing_archive_content(self):
        shutil.rmtree(self.root / "archives/tandoor/dex")
        with self.assertRaisesRegex(ValueError, "Missing dependency"):
            self.turns()

    def test_illegal_archive_content(self):
        (self.root / "archives/tandoor/actions").mkdir()
        with self.assertRaisesRegex(ValueError, "Unexpected Tandoor"):
            self.turns()

    def test_wrong_order(self):
        os.environ.update(ARM="tandoor", PAIR="1")
        with self.assertRaisesRegex(ValueError, "pair order"):
            race.run(self.root, self.report, "begin", None)

    def test_forbid_reconverting_libraries(self):
        self.rebuild = True
        with self.assertRaisesRegex(ValueError, "DEX conversions"):
            self.turns()

    def test_different_apk_never_scored(self):
        self.contents = b"changed"
        with self.assertRaisesRegex(ValueError, "offline clean APK"):
            self.turns()
        self.assertNotIn("seconds", json.loads(self.report.read_text()))
