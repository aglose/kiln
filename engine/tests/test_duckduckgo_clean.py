import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import duckduckgo_clean as race


def seed(root):
    downloads = {name: root / name for name in ("gradle", "tandoor")}
    for folder in ["gradle/wrapper/dists", "gradle/caches/modules-2", "gradle/caches/transforms",
                   "tandoor/files", "tandoor/dex", "tandoor/actions"]:
        (root / folder).mkdir(parents=True)
    return downloads


class CleanComparison(unittest.TestCase):
    def test_downloads_only_even_after_failure(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            downloads = seed(root)
            for _ in range(2):
                with self.assertRaisesRegex(ValueError, "interrupted"), race.cold_state(root, downloads) as env:
                    gradle, store = map(Path, (env["GRADLE_USER_HOME"], env["TANDOOR_STORE"]))
                    self.assertTrue((gradle / "wrapper/dists").is_dir())
                    self.assertEqual(list((gradle / "caches").iterdir()), [gradle / "caches/modules-2"])
                    self.assertEqual(list(store.iterdir()), [store / "files"])
                    (store / "dex").mkdir()
                    (gradle / "caches/transforms").mkdir()
                    raise ValueError("interrupted")
                self.assertTrue((downloads["tandoor"] / "files").exists())
                self.assertFalse((root / "state").exists())

    def test_no_reuse(self):
        for setting in race.SETTINGS:
            args = race.command("gradle", setting, True)
            for flag in ("--offline", "--no-build-cache", "--no-daemon", ":app:assemblePlayDebug"):
                self.assertIn(flag, args)
        for msg in (" FROM-CACHE", "Configuration cache entry reused", "Reusing configuration cache"):
            with self.assertRaisesRegex(ValueError, "reused"):
                race.output(None, "gradle", msg, None)
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            (root / "made.apk").touch()
            (root / "dex/key").mkdir(parents=True)
            steps = [dict(step=step, why="first time", start=0, seconds=1) for step in (":app apk", "lib dex")]
            report = dict(ok=True, signed=True, apk="made.apk", steps=steps, libraryDexKeys=["key"],
                          settings=dict(heap="6g", threads=4))

            def output():
                return race.output(root, "tandoor", json.dumps(report), root)

            with self.assertRaisesRegex(ValueError, "diagnostics"):
                output()
            report["warnings"] = [{"message": "x"}, {"message": "y"}]
            result = output()[1]
            self.assertEqual(result["external_dex"], 1)
            report["warnings"].reverse()
            self.assertEqual(output()[1]["warning_digest"], result["warning_digest"])
            report["warnings"][0]["message"] = "x"
            self.assertNotEqual(output()[1]["warning_digest"], result["warning_digest"])
            steps[0]["why"] = "restored from the action cache"
            with self.assertRaisesRegex(ValueError, "cold"):
                output()
            steps[0]["why"] = "first time"
            report["libraryDexKeys"] = ["other"]
            with self.assertRaisesRegex(ValueError, "DEX"):
                output()

    def test_alternation_selection_parity_and_medians(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            downloads = seed(root)
            (root / "tandoor.lock").touch()
            report = root / "result.json"
            calls = []

            def sample(root, template, tool, phase, pair, setting, env):
                calls.append((phase, pair, tool, setting))
                elapsed = {"tiered": 500, "C1": 400, None: 100}[setting] if phase != "prime" else 2000
                return dict(tool=tool, phase=phase, pair=pair, build=elapsed, seconds=elapsed+5,
                            steps=[], sha256="same", identity="app", warning_digest="same", warning_count=1)

            with patch.dict(os.environ, TANDOOR_STORE=str(downloads["tandoor"]), JAVA_HOME="jdk",
                            GRADLE_USER_HOME=str(downloads["gradle"]), GITHUB_SHA="sha",
                            GITHUB_STEP_SUMMARY=str(root / "summary")), patch.object(race.ddg, "checkout"), \
                    patch.object(race.ci, "prepare", return_value=root), patch.object(race.shutil, "which", return_value=__file__), \
                    patch.object(race.ddg, "verify_apk"), patch.object(race.ci, "compare", return_value={"differences": []}) as compare, \
                    patch.object(race, "sample", side_effect=sample), patch.object(race, "apk_layout"), \
                    patch.object(race, "require_same_apk") as parity, patch("builtins.print"):
                race.benchmark(root, root, report)
                self.assertEqual(calls[-4:], [("measure", 1, "gradle", "C1"), ("measure", 1, "tandoor", None),
                                              ("measure", 2, "tandoor", None), ("measure", 2, "gradle", "C1")])
                self.assertEqual(compare.call_count, 3)
                self.assertEqual(parity.call_count, 2)
                result = json.loads(report.read_text())
                self.assertTrue(result["build"]["target_met"])
                self.assertFalse(result["seconds"]["target_met"])
                parity.side_effect = AssertionError("different")
                with self.assertRaisesRegex(AssertionError, "different"):
                    race.benchmark(root, root, report)
                self.assertNotIn("seconds", json.loads(report.read_text()))
