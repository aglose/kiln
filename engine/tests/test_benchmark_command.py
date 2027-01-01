"""Offline contract checks for the single-command Android comparison."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location("android_evaluation", Path(__file__).resolve().parents[1] / "benchmark.py")
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


class Benchmark(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()

    def test_copy_uses_commit_and_leaves_workspace_alone(self):
        src = self.root / "project"
        src.mkdir()
        def git(*args):
            subprocess.run(["git", *args], cwd=src, check=True, capture_output=True)
        git("init", "-q")
        wrapper = src / "gradlew"
        wrapper.write_text("original")
        wrapper.chmod(0o755)
        git("add", "gradlew")
        git("-c", "user.name=Test", "-c", "user.email=test@example.org", "commit", "-qm", "fixture")
        wrapper.write_text("working copy")
        (src / "local.properties").write_text("sdk.dir=/example")
        (src / "private").write_text("local only")
        dest, rev = bench.clone(src, self.root / "trial", os.environ.copy())
        self.assertEqual(len(rev), 40)
        self.assertEqual((dest / "gradlew").read_text(), "original")
        self.assertFalse((dest / "private").exists())
        (dest / "local.properties").write_text("changed")
        self.assertEqual((src / "local.properties").read_text(), "sdk.dir=/example")
        self.assertEqual(wrapper.read_text(), "working copy")

    def test_selection(self):
        apps = [{"path": name, "kind":"androidApplication"} for name in (":phone", ":tablet")]
        model = {"modules": apps}
        with self.assertRaises(bench.Blocked):
            bench.select_app(model, None)
        self.assertEqual(bench.select_app(model, ":tablet"), apps[1])
        apps.append({"path":":app", "kind":"androidApplication"})
        self.assertEqual(bench.select_app(model, None), apps[2])

    def test_checks_reports_not_just_exit_status(self):
        xml = self.root / "TEST-demo.xml"
        xml.write_text('<testsuite><testcase name="a" classname="Sample"/></testsuite>')
        self.assertEqual(bench.test_results([self.root]), [("Sample", "a", "pass")])
        xml.write_text('<testsuite><testcase name="a" classname="Sample"><skipped/></testcase></testsuite>')
        with self.assertRaises(bench.Blocked):
            bench.test_results([xml])
        xml.write_text('<issues><issue id="Leak" severity="Warning"><location file="x/F.kt" line="3"/></issue></issues>')
        self.assertEqual(bench.lint_results([xml]), [("Leak", "Warning", "F.kt", "3")])
        with self.assertRaises(bench.Blocked):
            bench.lint_results([])

    def test_application_id_is_not_the_platform_codename(self):
        line = "package: name='demo.app' versionCode='12' versionName='1.2' platformBuildVersionCodename='16'"
        self.assertEqual(bench.apk_identity(line), dict(name="demo.app", versionCode="12", versionName="1.2"))
        with self.assertRaises(bench.Blocked):
            bench.apk_identity("package: platformBuildVersionCodename='16'")

    def test_rejects_stale_edit_even_when_package_exists(self):
        path = self.root / "debug.apk"
        with zipfile.ZipFile(path, "w") as z:
            z.writestr("AndroidManifest.xml", "manifest")
            z.writestr("classes2.dex", "td_probe_body_1")
        self.assertEqual(len(bench.inspect_package(path, "td_probe_body_1", False)), 64)
        with self.assertRaises(bench.Blocked):
            bench.inspect_package(path, "td_probe_body_1_added", False)

    def race(self):
        report = dict(project="</script><script>alert(1)</script>", jobs=[], rounds=3)
        return bench.Race(SimpleNamespace(out=self.root, variant="debug", rounds=3, project_gradle_only=False),
                          "td", self.root, report, {})

    def test_rotates_order_scores_fastest_complete_arm_and_escapes_html(self):
        race = self.race()
        times = {"Tandoor":2, "Gradle":10, "Gradle tuned":4}
        row = race.record("Clean APK")
        with patch.object(race, "run", side_effect=lambda t,*a: ({"seconds":times[t]}, "apk")):
            for i in range(3):
                race.pair(row, i)
        row["status"] = "checked"
        bench.save(self.root, race.report)
        stored = json.loads((self.root / "results.json").read_text())["jobs"][0]
        self.assertEqual([next(iter(p)) for p in stored["pairs"]], race.tools)
        self.assertEqual(stored["reductionPct"], 50)
        self.assertNotIn(race.report["project"], (self.root / "index.html").read_text())

    def test_clean_mismatch_never_earns_a_speedup(self):
        race = self.race()
        row = race.record("Body edit")
        with patch.object(race, "run", side_effect=lambda *a, **kw: ({"seconds":1}, "clean" if kw else "bad")):
            with self.assertRaisesRegex(bench.Blocked, "clean"):
                race.pair(row, 0, "marker")
        self.assertFalse(row["pairs"])

    def test_report_mismatch_retains_unscored_times(self):
        race = self.race()
        def run(tool, *args):
            return {"seconds":1}, [] if tool == "Tandoor" else [("OldTargetApi", "Warning", "build.gradle", "3")]
        with patch.object(race, "run", side_effect=run):
            race.independent("Lint")
        row = race.report["jobs"][0]
        self.assertIn("OldTargetApi", row["reason"])
        self.assertEqual(row["status"], "blocked")
        self.assertEqual(len(row["unscored"]), 3)
        self.assertNotIn("reductionPct", row)

    def test_failed_tuning_keeps_project_comparison(self):
        race = self.race()
        def run(tool, *args):
            if tool == "Gradle tuned":
                raise bench.Blocked("configuration cache unsupported")
            return {"seconds":1}, "apk"
        with patch.object(race, "run", side_effect=run):
            race.independent("Clean APK")
        row = race.report["jobs"][0]
        self.assertIn("tuningIssue", row)
        self.assertEqual(row["medians"], {"Tandoor":1, "Gradle":1})


if __name__ == "__main__":
    unittest.main()
