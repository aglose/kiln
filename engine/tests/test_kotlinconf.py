from contextlib import nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import kotlinconf_memory as memory
from kotlinconf_edits import evidence
from kotlinconf_migrate import migrate
from kotlinconf_memory import compare
from kotlinconf_profile import MESSAGE, PAYLOAD, verify
from kotlinconf_tests import cases


class KotlinConfChecks(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_memory_profiles_require_the_same_revision_and_ordered_apks(self):
        a = dict(label="initial", sha256="a")
        b = dict(label="edit 1", sha256="b")
        before = dict(revision="abc", samples=[a, b])
        compare(before, dict(before, samples=[a, dict(b, seconds=1.0)]))
        for after in (dict(before, revision="xyz"), dict(before, samples=[b, a]),
                      dict(before, samples=[a]), dict(before, samples=[a, dict(b, sha256="a")])):
            with self.assertRaises(ValueError):
                compare(before, after)

    def test_edit_evidence_normalizes_generated_paths_and_detects_changes(self):
        a, b = self.root / "out0", self.root / "out1"
        for out in (a, b):
            shared = out / "debug/app/shared"
            (shared / "kotlin").mkdir(parents=True)
            (shared / "names").write_bytes(bytes(out) + b"/generated.kt\0lookup")
            (shared / "kotlin/Main.class").write_bytes(b"class")
        self.assertEqual(evidence(a), evidence(b))
        (shared / "names").write_bytes(bytes(b) + b"/generated.kt\0other")
        self.assertNotEqual(evidence(a)["lookups"], evidence(b)["lookups"])
        (shared / "kotlin/Main.class").write_bytes(b"edited")
        self.assertNotEqual(evidence(a)["classes"], evidence(b)["classes"])

    def test_memory_profile_checks_each_clean_apk_and_warm_reuse(self):
        source = self.root / memory.SOURCE
        asset = self.root / memory.ASSET
        for path in (source, asset):
            path.parent.mkdir(parents=True, exist_ok=True)
        asset.write_bytes(b"resource")
        bad = None

        def measure(root, session, label, **kwargs):
            out = Path(session[1]["KILN_OUT"])
            state = out / "debug/state.json"
            state.parent.mkdir(exist_ok=True)
            if label != "unchanged" or bad == "state":
                state.write_bytes(b"{}")
                if label == "unchanged":
                    state.replace(out / "old")
                    state.touch()
            message = source.read_bytes()
            with ZipFile(out / "debug.apk", "w") as apk:
                apk.writestr(PAYLOAD, asset.read_bytes())
                apk.writestr("classes.dex", message)
            step = {":app:shared kotlin": dict(restored=label.startswith("undo") and bad != "restore")}
            return dict(label=label, peak_rss_kib=1, ran=int(label != "unchanged"), compilers=step,
                        sha256="other" if label == bad else message.hex(), _layout=({}, None), _steps=[])

        def run():
            source.write_bytes(MESSAGE)
            return memory.profile(self.root, rounds=2, check_reuse=True, clean_all=True)

        with patch.object(memory.subprocess, "run"), patch.object(memory, "measure", measure), \
                patch.object(memory, "server", lambda root, out: nullcontext((None, {"KILN_OUT": out}))):
            self.assertEqual([row["label"] for row in run()][-2:], ["clean edit 1", "clean edit 2"])
            for bad, cause in [("state", "rewrote"), ("restore", "restore"), ("clean edit 1", "APK mismatch")]:
                with self.assertRaisesRegex((AssertionError, ValueError), cause):
                    run()

    def test_destination_must_be_new_and_outside_the_source(self):
        source = self.root / "source"
        source.mkdir()
        alias = self.root / "alias"
        alias.symlink_to(source)
        dangling = self.root / "dangling"
        dangling.symlink_to(self.root / "absent")
        for dest in (self.root, source / "nested", alias / "nested", dangling):
            with self.subTest(dest=dest), self.assertRaisesRegex(ValueError, "new destination"):
                migrate(source, dest)

    def test_apk_marker_must_be_in_a_class_dex(self):
        apk = self.root / "app.apk"
        with ZipFile(apk, "w") as package:
            package.writestr(PAYLOAD, b"current")
            package.writestr("assets/archive.dex", MESSAGE)
            package.writestr("classes.dex", b"old")
        with self.assertRaisesRegex(ValueError, "Kotlin string"):
            verify(apk, MESSAGE, b"current")
        with ZipFile(apk, "a") as package:
            package.writestr("classes2.dex", MESSAGE)
        verify(apk, MESSAGE, b"current")
        with self.assertRaisesRegex(ValueError, "stale"):
            verify(apk, MESSAGE, b"edited")

    def test_junit_inventory_rejects_missing_duplicate_and_skipped_tests(self):
        report = self.root / "suite.xml"
        tests = [f'<testcase classname="Example" name="case{i}[jvm]"/>' for i in range(10)]
        report.write_text("<testsuite>" + "".join(tests) + "</testsuite>")
        self.assertEqual(cases(self.root), [("Example", f"case{i}") for i in range(10)])
        for last in ("", tests[0], tests[-1].replace("/>", "><skipped/></testcase>")):
            report.write_text("<testsuite>" + "".join(tests[:-1]) + last + "</testsuite>")
            with self.subTest(last=last), self.assertRaises(AssertionError):
                cases(self.root)
