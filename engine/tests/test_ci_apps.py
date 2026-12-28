import json
from pathlib import Path
from subprocess import CalledProcessError, CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import ci_apps as ci


class AppComparison(unittest.TestCase):
    def test_only_rate_limited_online_warmup_retries(self):
        app = ci.APPS["kotlinconf"]
        limited = CompletedProcess(["gradlew"], 1, "Received status code 429 from server: Too Many Requests")
        failed = CompletedProcess(["gradlew"], 1, "Compilation failed")
        success = CompletedProcess(["gradlew"], 0, "> Task :compile FROM-CACHE")
        with TemporaryDirectory() as tmp, patch("builtins.print"):
            project = Path(tmp)
            apk = project / "app/androidApp/build/outputs/apk/debug/test.apk"
            apk.parent.mkdir(parents=True)
            apk.touch()
            with patch.object(ci.subprocess, "run", side_effect=[limited, success]) as run, \
                    patch.object(ci.time, "sleep") as sleep:
                path, stats = ci.gradle_build(app, project, offline=False)
                self.assertEqual((path, stats["restored"]), (apk, 1))
                self.assertEqual(run.call_args_list[0], run.call_args_list[1])
                sleep.assert_called_once_with(60)
            for offline, error, count in [(True, limited, 1), (False, failed, 1), (False, limited, 3)]:
                with patch.object(ci.subprocess, "run", return_value=error) as run, \
                        patch.object(ci.time, "sleep") as sleep:
                    with self.assertRaises(CalledProcessError):
                        ci.gradle_build(app, project, offline)
                    self.assertEqual(run.call_count, count)
                    self.assertEqual(sleep.call_count, count - 1)

    def test_two_fresh_edits_in_opposite_orders_and_clean_control(self):
        with TemporaryDirectory() as tmp, patch.object(ci, "clone"), patch.object(ci, "prepare"), \
                patch.object(ci.shutil, "which", return_value=__file__), \
                patch.object(ci, "compare", return_value={}), patch("builtins.print"), \
                patch.dict(ci.os.environ, GITHUB_STEP_SUMMARY=""):
            work = Path(tmp)
            calls = []
            failure = None

            def fake(app, template, tool, project, phase, marker):
                calls.append((tool, phase, marker))
                bad = failure == "clean" and phase == "clean"
                return dict(tool=tool, phase=phase, marker=marker, identity=app.package,
                            seconds=1000 if phase != "measure" else (20 if tool == "gradle" else 5),
                            sha256="stale" if bad else marker, restored=int(failure != tool and phase == "measure"))

            with patch.object(ci, "run", fake), patch.object(ci, "clean_differences", return_value={}):
                ci.benchmark("kotlinconf", work, work, work)
                report = json.loads((work / "result.json").read_text())
                self.assertEqual([t for t, p, m in calls if p == "measure"], ["gradle", "tandoor", "tandoor", "gradle"])
                self.assertEqual([m for t, p, m in calls if p == "clean"], ["TandoorCiEdit1", "TandoorCiEdit2"])
                self.assertTrue(report["target_met"])
                self.assertEqual(report["saved_percent"], 75)
                self.assertEqual(report["throughput"], 4)
                for failure, message in [("clean", "independent clean"), ("gradle", "gradle build cache"),
                                         ("tandoor", "tandoor build cache")]:
                    with self.assertRaisesRegex(ValueError, message):
                        ci.benchmark("kotlinconf", work, work, work)

            self.assertEqual(json.loads((work / "mismatch.json").read_text())["marker"], "TandoorCiEdit1")

    def test_clean_run_keeps_measured_apk_and_evidence_after_checkout_removal(self):
        with TemporaryDirectory() as tmp, patch.object(ci, "edit"), patch.object(ci, "verify", return_value="identity"), patch("builtins.print"):
            work = Path(tmp)
            template = work / "template"
            template.mkdir()
            app = ci.APPS["duckduckgo"]

            def build(app, project, offline, clean):
                variant = project / ".tandoor" / app.variant
                dex = variant / "app/dex/classes.dex"
                dex.parent.mkdir(parents=True)
                dex.write_text(str(clean))
                (variant / "state.json").write_text('{"steps": {}}')
                apk = variant / "app.apk"
                with ZipFile(apk, "w") as z:
                    z.write(dex, "classes.dex")
                return apk, {}

            with patch.object(ci, "tandoor_build", build):
                for phase in ("measure", "clean"):
                    ci.run(app, template, "tandoor", work / "checkout", phase, "TandoorCiEdit1")
                    self.assertFalse((work / "checkout").exists())
            diff = ci.clean_differences(work)
            self.assertEqual(diff["entries"]["examples"], ["classes.dex"])
            self.assertEqual(diff["module_dex"]["count"], 1)
            self.assertEqual(diff["dex_inputs"]["count"], 0)

    def test_clean_differences_separate_class_inputs_from_dex_and_packaging(self):
        with TemporaryDirectory() as tmp:
            work = Path(tmp)
            for phase, apk in [("measure", "tandoor.apk"), ("clean", "clean.apk")]:
                state = {"steps": {":app dex": {"files": {"A.class": phase}}, ":empty dex": {}}}
                (work / f"{phase}-state.json").write_text(json.dumps(state))
                (work / f"{phase}-dex.json").write_text(json.dumps({"app/dex/classes.dex": phase}))
                with ZipFile(work / apk, "w") as z:
                    z.writestr("classes.dex", phase)
                    z.writestr("res/same", "same")
            diff = ci.clean_differences(work)
            self.assertEqual(diff["entries"]["examples"], ["classes.dex"])
            self.assertEqual(diff["dex_inputs"]["examples"], [":app dex/A.class"])
            self.assertEqual(diff["module_dex"]["examples"], ["app/dex/classes.dex"])
            self.assertFalse(diff["order_changed"])
            with ZipFile(work / "clean.apk", "w") as z:
                z.writestr("res/same", "same")
                z.writestr("classes.dex", "measure")
            diff = ci.clean_differences(work)
            self.assertEqual(diff["entries"]["count"], 0)
            self.assertTrue(diff["order_changed"])

    def test_edit_rejects_stale_checkout(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "MainActivity.kt"
            path.write_text("    override fun onCreate(savedInstanceState: Bundle?) {\n    }\n")
            ci.edit(path, "TandoorCiEdit1")
            self.assertIn("TandoorCiEdit1", path.read_text())
            with self.assertRaises(ValueError):
                ci.edit(path, "TandoorCiEdit2")

    def test_apk_must_contain_only_current_marker(self):
        app = ci.APPS["kotlinconf"]
        with TemporaryDirectory() as tmp, patch.dict(ci.os.environ, ANDROID_HOME=tmp), \
                patch.object(ci.subprocess, "run"), patch.object(ci, "dump", return_value=f"package: name='{app.package}' "):
            apk = Path(tmp) / "app.apk"
            with ZipFile(apk, "w") as z:
                z.writestr("classes.dex", b"TandoorCiEdit1")
                z.writestr("assets/name", b"TandoorCiEdit2")
            ci.verify(apk, app, "TandoorCiEdit1")
            for marker in ("", "TandoorCiEdit2"):
                with self.assertRaisesRegex(ValueError, "Wrong edit"):
                    ci.verify(apk, app, marker)
            with ZipFile(apk, "a") as z:
                z.writestr("classes2.dex", b"TandoorCiEdit2")
            with self.assertRaisesRegex(ValueError, "Wrong edit"):
                ci.verify(apk, app, "TandoorCiEdit2")

    def test_manifest_preserves_attribute_owner(self):
        first = "E: app\n  E: a\n    A: exported=true\n  E: b"
        swapped = "E: app\n  E: b\n  E: a\n    A: exported=true"
        changed = "E: app\n  E: a\n  E: b\n    A: exported=true"
        self.assertEqual(ci.manifest_elements(first), ci.manifest_elements(swapped))
        self.assertNotEqual(ci.manifest_elements(first), ci.manifest_elements(changed))

    def test_only_known_trailing_space_is_allowed(self):
        a = '    resource 0x01 string/leak_canary_about_message\n      () "about<br><br> "'
        b = a[:-2] + '"'
        self.assertTrue(ci.compare_resources("duckduckgo", a, b))
        for name, other in [("nowinandroid", b), ("duckduckgo", b.replace("about<", "changed<"))]:
            with self.assertRaisesRegex(ValueError, "resource"):
                ci.compare_resources(name, a, other)


if __name__ == "__main__":
    unittest.main()
