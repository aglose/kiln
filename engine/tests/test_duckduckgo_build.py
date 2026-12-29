"""Verify both copyConfigPatches paths and multi-module JUnit comparison."""
from contextlib import redirect_stdout
import hashlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile, ZipInfo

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


class OriginalGenerator(unittest.TestCase):
    def setUp(self):
        environment = patch.dict(fixture.os.environ)
        environment.start()
        self.addCleanup(environment.stop)
        fixture.os.environ.pop("ORG_GRADLE_PROJECT_config_patches", None)
        directory = tempfile.TemporaryDirectory(prefix="ddg test ")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        (self.root / "gradle").mkdir()
        self.module = self.root / fixture.MODULE
        self.module.mkdir(parents=True)
        self.script = self.module / "build.gradle"
        self.script.write_text(SCRIPT)
        self.local = self.module / "local.properties"
        self.inputs = self.module / "config-patches"
        self.generated = self.module / "build/generated/assets/configPatches"
        self.targets = fixture.test_modules("internalDebug")
        digest = patch.object(fixture, "SCRIPT_SHA", hashlib.sha256(SCRIPT.encode()).hexdigest())
        digest.start()
        self.addCleanup(digest.stop)
        gradle = patch.object(fixture.subprocess, "run", side_effect=self.copy_patches)
        self.gradle = gradle.start()
        self.addCleanup(gradle.stop)

    def copy_patches(self, args, *, cwd, check):
        self.assertEqual(cwd, self.root)
        self.assertTrue(check)
        self.assertIn(":privacy-config-internal:copyConfigPatches", args)
        self.assertEqual(self.script.read_text(), SCRIPT)
        paths = [self.inputs / name for name in ("second.json", "first.json")]
        selection = "config_patches=" + ",".join(map(str, paths))
        self.assertEqual(self.local.read_text().splitlines(), [selection])
        self.assertEqual([arg for arg in args if arg.startswith("-Pconfig_patches=")], ["-P" + selection])
        self.generated.mkdir(parents=True)
        for path in paths:
            (self.generated / path.name).write_bytes(path.read_bytes())

    def test_only_internal_debug_uses_original_generator(self):
        source = self.root / "source"
        with patch.object(fixture, "prepare") as prepare, patch.object(fixture, "build"):
            for variant, original in (("internalDebug", True), ("playDebug", False)):
                fixture.run(source, self.root, variant)
                prepare.assert_called_with(source, self.root, variant, original_generator=original)
        with patch.object(fixture, "checkout") as checkout:
            for variant, options in (("playDebug", {}), ("internalDebug", {"revision": "unknown"}),
                                     ("internalDebug", {"patches": {"custom.json": b"{}"}})):
                with self.subTest(variant=variant, options=options), self.assertRaises(ValueError):
                    fixture.prepare(source, self.root, variant, original_generator=True, **options)
            checkout.assert_not_called()

    def test_original_inputs_survive_reference_and_edit_restore(self):
        fixture.original_generator_reference(self.root, self.targets)
        self.gradle.assert_called_once()
        self.assertFalse(self.generated.exists())
        self.assertFalse((self.root / "local.properties").exists())
        self.assertEqual((self.root / "gradle/tandoor-inputs.txt").read_text(), "app/version/version.properties\n")
        local = self.local.read_bytes()
        apk = self.root / "app.apk"
        contents = []

        def package(*args):
            with ZipFile(apk, "w") as archive:
                for name in fixture.PATCHES:
                    data = (self.inputs / name).read_bytes()
                    archive.writestr(ZipInfo("assets/" + name), data)
                    contents.append(data)
            return {"steps": [{"step": ":privacy-config-internal assets"}, {"step": ":app apk"}]}

        package()
        digest = hashlib.sha256(apk.read_bytes()).hexdigest()
        with patch.object(fixture, "tandoor", side_effect=package), redirect_stdout(io.StringIO()):
            fixture.edit_patch(self.root, "internalDebug", apk, digest)
        original = list(fixture.PATCHES.values())
        self.assertEqual(contents, original + [b'{"value":42}\n', original[1]] + original)
        self.assertEqual(self.local.read_bytes(), local)
        self.assertEqual(self.script.read_text(), SCRIPT)

    def test_reject_inherited_patch_selection_before_gradle(self):
        with patch.dict(fixture.os.environ, ORG_GRADLE_PROJECT_config_patches="/unrelated/patch.json"):
            with self.assertRaisesRegex(ValueError, "Unset ORG_GRADLE_PROJECT_config_patches"):
                fixture.original_generator_reference(self.root, self.targets)
        self.gradle.assert_not_called()
        self.assertFalse(self.local.exists())
        self.assertFalse(self.inputs.exists())

    def test_preserve_existing_inputs(self):
        self.local.write_text("config_patches=/user/patch.json\n")
        with self.assertRaises(ValueError):
            fixture.original_generator_reference(self.root, self.targets)
        self.gradle.assert_not_called()
        self.assertEqual(self.local.read_text(), "config_patches=/user/patch.json\n")
        self.assertFalse(self.inputs.exists())

    def test_changed_script_before_reference(self):
        self.script.write_text(SCRIPT + "// changed")
        with self.assertRaises(ValueError):
            fixture.original_generator_reference(self.root, self.targets)
        self.gradle.assert_not_called()

    def test_changed_script_during_reference(self):
        def change(*args, **kwargs):
            self.copy_patches(*args, **kwargs)
            self.script.write_text(SCRIPT + "// changed")

        self.gradle.side_effect = change
        with self.assertRaises(ValueError):
            fixture.original_generator_reference(self.root, self.targets)

    def test_preserve_existing_patch(self):
        self.inputs.mkdir()
        path = self.inputs / "second.json"
        path.write_bytes(b"user input")
        with self.assertRaises(ValueError):
            fixture.original_generator_reference(self.root, self.targets)
        self.gradle.assert_not_called()
        self.assertEqual(path.read_bytes(), b"user input")
        self.assertFalse(self.local.exists())

    def test_reject_ambiguous_paths(self):
        root = self.root / "one,two"
        module = root / fixture.MODULE
        module.mkdir(parents=True)
        (module / "build.gradle").write_text(SCRIPT)
        with self.assertRaises(ValueError):
            fixture.original_generator_reference(root, self.targets)
        self.gradle.assert_not_called()
        self.assertFalse((module / fixture.PATCH_DIR).exists())

    def test_bad_reference_output_is_preserved(self):
        def corrupt(*args, **kwargs):
            self.copy_patches(*args, **kwargs)
            (self.generated / "first.json").write_bytes(b"unexpected")

        self.gradle.side_effect = corrupt
        with self.assertRaises(ValueError):
            fixture.original_generator_reference(self.root, self.targets)
        self.assertEqual((self.generated / "first.json").read_bytes(), b"unexpected")
        self.assertEqual((self.inputs / "first.json").read_bytes(), fixture.PATCHES["first.json"])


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
