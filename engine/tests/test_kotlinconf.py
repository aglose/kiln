from contextlib import nullcontext
import json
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

    def test_summary_excludes_initial_undo_and_clean_builds(self):
        edit = dict(label="edit 1", seconds=2.5, peak_rss_kib=2048,
                    compilers={":app:shared kotlin": {"seconds": 2.1}},
                    dex_seconds=0.2, apk_seconds=0.1)
        rows = [dict(label="initial"), edit, dict(label="undo 1"),
                dict(edit, label="edit 2", seconds=1.5), dict(label="clean edit 1")]
        out, markdown = self.root / "results.json", self.root / "summary.md"
        markdown.write_text("Previous step\n")
        with patch.dict(memory.os.environ), patch.object(memory.shutil, "which", return_value=__file__), \
                patch.object(memory.subprocess, "check_output", return_value="java 21"), \
                patch.object(memory.platform, "platform", return_value="test"), patch.object(memory, "migrate"), \
                patch.object(memory, "profile", return_value=rows):
            memory.main([str(self.root), "--out", str(out), "--summary", str(markdown)])
        self.assertEqual(json.loads(out.read_text())["samples"], rows)
        summary = markdown.read_text(encoding="utf-8")
        self.assertTrue(summary.startswith("Previous step\n"))
        self.assertIn("| edit 1 | 2500 | 2100 | 200 | 100 | 2.0 |", summary)
        self.assertIn("| Median | 2000 | 2100 | 200 | 100 |", summary)
        self.assertNotIn("undo", summary)
        self.assertNotIn("clean", summary)

    def test_memory_profile_checks_each_clean_apk_and_warm_reuse(self):
        source = self.root / memory.SOURCE
        asset = self.root / memory.ASSET
        for path in (source, asset):
            path.parent.mkdir(parents=True, exist_ok=True)
        asset.write_bytes(b"resource")
        bad = None

        def measure(root, session, label, **kwargs):
            out = Path(session[1]["TANDOOR_OUT"])
            state = out / "debug/state.json"
            state.parent.mkdir(exist_ok=True)
            if label != "unchanged" or bad == "state":
                state.write_bytes(b"{}")
                if label == "unchanged":
                    state.replace(out / "old")
                    state.touch()
            message = source.read_bytes()
            shared = out / "debug/app/shared"
            (shared / "kotlin").mkdir(parents=True, exist_ok=True)
            (shared / "kotlin/Main.class").write_bytes(b"stale" if bad == "classes" and label == "undo 1" else message)
            (shared / "names").write_bytes(b"stale" if bad == "lookups" and label == "clean edit 2" else message)
            with ZipFile(out / "debug.apk", "w") as apk:
                apk.writestr(PAYLOAD, asset.read_bytes())
                apk.writestr("classes.dex", message)
            step = {":app:shared kotlin": dict(restored=(label.startswith("undo") and bad != "restore")
                                                   or (label == "edit 1" and bad == "history"))}
            return dict(label=label, peak_rss_kib=1, ran=int(label != "unchanged"), compilers=step,
                        _seconds={":app:shared dex": 0.2, memory.APP + " apk": 0.1},
                        sha256="other" if label == bad else message.hex(), _layout=({}, None), _steps=[])

        def run():
            source.write_bytes(MESSAGE)
            return memory.profile(self.root, rounds=2, check_reuse=True, clean_all=True)

        with patch.object(memory.subprocess, "run"), patch.object(memory, "measure", measure), \
                patch.object(memory, "server", lambda root, out: nullcontext((None, {"TANDOOR_OUT": out}))):
            rows = run()
            self.assertEqual((rows[2]["dex_seconds"], rows[2]["apk_seconds"]), (0.2, 0.1))
            self.assertNotIn("dex_seconds", rows[1])
            self.assertEqual([row["label"] for row in rows][-2:], ["clean edit 1", "clean edit 2"])
            for bad, cause in [("state", "rewrote"), ("restore", "restore"), ("clean edit 1", "APK mismatch"),
                               ("classes", "Different shared classes"), ("lookups", "Different shared lookups"),
                               ("history", "Unexpected history hit")]:
                with self.assertRaisesRegex((AssertionError, ValueError), cause):
                    run()

    def test_mixed_header_requires_an_isolated_edit_and_a_matching_clean_apk(self):
        source = self.root / memory.HEADER
        source.parent.mkdir(parents=True)
        source.write_bytes(b'"Schedule"')
        bad = None

        def build(root, *args, env):
            apk = Path(env["TANDOOR_OUT"]) / "app.apk"
            text = source.read_bytes()
            fresh = not apk.exists()
            apk.write_bytes(b"bad" if fresh and bad == "parity" else text)
            isolated = not fresh and bad != "fallback" and text == b'"Agenda01"'
            step = dict(step=":app:ui-components kotlin", why="KMP string edit" if isolated else "full")
            return dict(apk=str(apk), signed=True, steps=[step])

        with patch.object(memory, "tandoor", build), \
                patch.object(memory, "server", lambda root, out: nullcontext((None, {"TANDOOR_OUT": out}))):
            self.assertEqual(len(memory.mixed_edits(self.root)), 4)
            for bad, cause in [("fallback", "isolated edit"), ("parity", "clean build")]:
                with self.assertRaisesRegex(ValueError, cause):
                    memory.mixed_edits(self.root)
                self.assertEqual(source.read_bytes(), b'"Schedule"')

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
