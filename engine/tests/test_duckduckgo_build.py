"""Verify the declarative copyConfigPatches migration and multi-module JUnit comparison."""
from contextlib import redirect_stdout
import hashlib
import io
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
tasks.register('copyConfigPatches') { doLast { } }
"""


def write_junit_xml(directory, suites):
    directory.mkdir(parents=True, exist_ok=True)
    for classname, cases in suites.items():
        body = []
        for item in cases:
            if isinstance(item, tuple):
                name, tag = item
                body.append(f'  <testcase classname="{classname}" name="{name}"><{tag}/></testcase>')
            else:
                body.append(f'  <testcase classname="{classname}" name="{item}"/>')
        xml = f'<testsuite name="{classname}">\n' + "\n".join(body) + "\n</testsuite>\n"
        (directory / f"TEST-{classname}.xml").write_text(xml, encoding="utf-8")


class Migration(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.module = Path(directory.name)
        self.script = self.module / "build.gradle"
        self.script.write_text(SCRIPT)
        self.assets = self.module / "src/main/assets"
        self.patches = self.module / fixture.PATCH_DIR
        self.output = self.module / "build/generated/assets/configPatches"
        digest = patch.object(fixture, "SCRIPT_SHA", hashlib.sha256(SCRIPT.encode()).hexdigest())
        digest.start()
        self.addCleanup(digest.stop)

    def test_patch_inputs_preserve_selection_and_reject_unsafe_names(self):
        paths = []
        for name, data in fixture.PATCHES.items():
            path = self.module / name
            path.write_bytes(data)
            paths.append(path)
        self.assertEqual(list(fixture.patch_inputs(paths).items()), list(fixture.PATCHES.items()))
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            fixture.patch_inputs([paths[0], self.module / "SECOND.json"])
        for name in ["a'b.json", "a,b.json", "a.json\n", "a.txt"]:
            with self.assertRaisesRegex(ValueError, "Unsupported"):
                fixture.patch_inputs([self.module / name])

    def test_disabled(self):
        fixture.snapshot(self.module, {})
        self.assertFalse(self.assets.exists())
        self.assertFalse(self.patches.exists())
        script = self.script.read_text()
        self.assertIn("preserve settings", script)
        self.assertIn("tasks.register('copyConfigPatches', Copy)", script)
        self.assertIn("from([])", script)
        self.assertNotIn("doLast", script)

    def test_preserve_order_and_bytes_with_declarative_copy(self):
        self.output.mkdir(parents=True)
        for name, content in reversed(list(fixture.PATCHES.items())):
            (self.output / name).write_bytes(content)
        fixture.snapshot(self.module, fixture.PATCHES)
        self.assertFalse(self.output.exists())
        self.assertFalse(self.assets.exists())
        self.assertEqual({p.name: p.read_bytes() for p in self.patches.iterdir()}, fixture.PATCHES)
        script = self.script.read_text()
        self.assertIn("tasks.register('copyConfigPatches', Copy)", script)
        self.assertIn("android.sourceSets.main.assets.srcDirs +=", script)
        self.assertNotIn("doLast", script)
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
        self.assets.rmdir()
        self.patches.mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "Unexpected"):
            fixture.snapshot(self.module, {"a.json": b"{}"})
        self.assertEqual(self.script.read_text(), SCRIPT)


class MultiModuleTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def test_variant_module_selection(self):
        play = fixture.test_modules("playDebug")
        internal = fixture.test_modules("internalDebug")
        self.assertEqual(len(play), 5)
        self.assertEqual(len(internal), 6)
        self.assertEqual(internal[:5], play)
        self.assertEqual(internal[-1][0], ":privacy-config-internal")
        self.assertEqual(fixture.test_modules("fdroidRelease"), ())
        self.assertEqual(fixture.test_modules("playRelease"), ())
        self.assertEqual(
            fixture.gradle_test_tasks([(":settings-api", "settings/settings-api", 14, "testDebugUnitTest"),
                                       (":lint-rules", "lint-rules", 10, "test")]),
            [":settings-api:testDebugUnitTest", ":lint-rules:test"],
        )

    def test_gradle_reference_runs_every_test_without_cache_or_predictive_selection(self):
        args = fixture.gradle_reference_args([(":cookies-store", "cookies/cookies-store", 7, "testDebugUnitTest"),
                                              (":lint-rules", "lint-rules", 10, "test")])
        self.assertIn("--no-build-cache", args)
        self.assertIn("-Dpts.enabled=false", args)
        # Every test task is followed by its own --rerun option.
        self.assertEqual(args[-4:], [":cookies-store:testDebugUnitTest", "--rerun", ":lint-rules:test", "--rerun"])

    def test_compare_test_suite_supports_android_and_pure_jvm_modules_with_warm_reuse(self):
        targets = (
            (":settings-api", "settings/settings-api", 2, "testDebugUnitTest"),
            (":pure-jvm", "pure/jvm", 1, "test"),
        )
        write_junit_xml(
            fixture.gradle_results_dir(self.root, "settings/settings-api", "testDebugUnitTest"),
            {"com.example.SettingsTest": ["first", "second"]},
        )
        write_junit_xml(
            fixture.gradle_results_dir(self.root, "pure/jvm", "test"),
            {"com.example.JvmTest": ["only"]},
        )
        tandoor_a = self.root / ".tandoor/playDebug/settings-api/xml"
        tandoor_b = self.root / ".tandoor/playDebug/pure-jvm/xml"
        write_junit_xml(tandoor_a, {"com.example.SettingsTest": ["second", "first"]})
        write_junit_xml(tandoor_b, {"com.example.JvmTest": ["only"]})

        calls = []

        def fake_tandoor(root, variant, *command, env=None):
            calls.append((variant, command))
            warm = len(calls) == 2
            return {
                "ok": True,
                "passed": 3,
                "failed": 0,
                "skipped": 0,
                "modules": [
                    {"module": ":settings-api", "passed": 2, "failed": 0, "skipped": 0,
                     "same": warm, "xml": str(tandoor_a.relative_to(root))},
                    {"module": ":pure-jvm", "passed": 1, "failed": 0, "skipped": 0,
                     "same": warm, "xml": str(tandoor_b.relative_to(root))},
                ],
            }

        log = io.StringIO()
        with patch.object(fixture, "tandoor", side_effect=fake_tandoor), redirect_stdout(log):
            fixture.compare_test_suite(self.root, "playDebug", targets)
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[0][1], ("test", ":settings-api", ":pure-jvm", "--once", "--locked", "--offline"))
        self.assertIn("All 3 tests across 2 modules", log.getvalue())

    def test_compare_test_suite_rejects_mismatches_missing_modules_and_skipped_cases(self):
        targets = (
            (":a", "a", 1, "testDebugUnitTest"),
            (":b", "b", 1, "test"),
        )
        write_junit_xml(fixture.gradle_results_dir(self.root, "a", "testDebugUnitTest"), {"A": ["t1"]})
        write_junit_xml(fixture.gradle_results_dir(self.root, "b", "test"), {"B": ["t2"]})
        tandoor_a = self.root / ".tandoor/a/xml"
        tandoor_b = self.root / ".tandoor/b/xml"
        write_junit_xml(tandoor_a, {"A": ["t1"]})
        write_junit_xml(tandoor_b, {"B": ["wrong"]})

        # Mismatched test case name fails.
        with patch.object(fixture, "tandoor", return_value={
            "ok": True, "passed": 2, "failed": 0, "skipped": 0,
            "modules": [
                {"module": ":a", "passed": 1, "failed": 0, "skipped": 0, "same": False, "xml": ".tandoor/a/xml"},
                {"module": ":b", "passed": 1, "failed": 0, "skipped": 0, "same": False, "xml": ".tandoor/b/xml"},
            ],
        }), self.assertRaises(AssertionError):
            fixture.compare_test_suite(self.root, "playDebug", targets)

        # Missing module in Tandoor report fails.
        write_junit_xml(tandoor_b, {"B": ["t2"]})
        with patch.object(fixture, "tandoor", return_value={
            "ok": True, "passed": 2, "failed": 0, "skipped": 0,
            "modules": [
                {"module": ":a", "passed": 2, "failed": 0, "skipped": 0, "same": False, "xml": ".tandoor/a/xml"},
            ],
        }), self.assertRaises(AssertionError):
            fixture.compare_test_suite(self.root, "playDebug", targets)

        # Warm run that re-executes (same=False) fails.
        with patch.object(fixture, "tandoor", return_value={
            "ok": True, "passed": 2, "failed": 0, "skipped": 0,
            "modules": [
                {"module": ":a", "passed": 1, "failed": 0, "skipped": 0, "same": False, "xml": ".tandoor/a/xml"},
                {"module": ":b", "passed": 1, "failed": 0, "skipped": 0, "same": False, "xml": ".tandoor/b/xml"},
            ],
        }), self.assertRaises(AssertionError):
            fixture.compare_test_suite(self.root, "playDebug", targets)

        # Skipped test case in XML fails.
        write_junit_xml(tandoor_b, {"B": [("t2", "skipped")]})
        with self.assertRaises(AssertionError):
            fixture.passed(tandoor_b)

        # Missing XML directory fails instead of returning an empty pass list.
        with self.assertRaises(AssertionError):
            fixture.passed(self.root / "no-such-xml")
