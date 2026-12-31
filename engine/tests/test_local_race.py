"""Exercise the local race without an SDK, JVM, or network."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from local_edits import CASES, Edits, PREVIEWS, PROJECTS, write
from local_race import TOOLS, check_marker, check_test, command, order, profile, ranking


class LocalRace(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()

    def fixture(self, app):
        tree = self.folder / app
        write(tree / PROJECTS[app].app / "src/main/AndroidManifest.xml", "<application></application>")
        if app in PREVIEWS:
            path, label = PREVIEWS[app]
            write(tree / path, label)
        return Edits(tree, app)

    def test_bodies_preserve_signature_and_switch_replays_both_files(self):
        for name in PROJECTS:
            e = self.fixture(name)
            for revision in range(1, 6):
                for level, file in e.files.items():
                    old = file.read_text().splitlines()
                    e.change(level + "-body", revision)
                    body = file.read_text().splitlines()
                    self.assertNotEqual(old[2], body[2])
                    self.assertEqual(old[-1], body[-1])
                    e.change(level + "-signature", revision)
                    edited = file.read_text().splitlines()
                    self.assertEqual(body[2], edited[2])
                    self.assertNotEqual(body[-1], edited[-1])
                for case in ("test", "compose", "value", "new-resource", "manifest"):
                    e.change(case, revision)
                with self.assertRaises(ValueError):
                    e.change("new-resource", revision)
                with TemporaryDirectory(dir=self.folder) as tmp:
                    switch = e.branches(Path(tmp) / "git", revision + 50)
                    for branch, n, value in (("a", revision, revision), ("b", revision + 50, revision + 150)):
                        switch(branch)
                        self.assertIn(f"local_app_{n}_body", e.files["app"].read_text())
                        self.assertIn(f"value_{value}", (e.values / "local_race.xml").read_text())
                    self.assertFalse((e.root / ".git").exists())

    def test_gradle_keeps_caches_daemon_and_incremental_compilation(self):
        p = PROJECTS["duckduckgo"]
        args = command(p, "gradle", "project", False, True)
        for flag in ("--daemon", "--parallel", "--configuration-cache", "--build-cache", "-Pkotlin.incremental=true",
                     "--offline", ":app:assemblePlayDebug"):
            self.assertIn(flag, args)
        self.assertNotIn("--once", command(p, "main", "project", False, True))
        for tool in TOOLS:
            self.assertIn("localrace.MessageTest", command(p, tool, "project", True, True))

    def test_pair_order_and_ranking_preserve_losses(self):
        self.assertEqual(order(0, 0), order(1, 1))
        self.assertEqual(order(0, 0), order(1, 0)[::-1])
        samples = [{tool: {case: {"seconds": 10 if tool == "gradle" else 1} for case in CASES}
                    for tool in order(i, 0)} for i in range(5)]
        for i, sample in enumerate(samples):
            sample["candidate"]["test"]["seconds"] = (11, 12, 999, 14, 10)[i]
        table = ranking(samples)
        self.assertEqual(table[0][:2], (7, "test"))
        self.assertEqual(table[0][3]["candidate"], [11, 12, 999, 14, 10])
        self.assertEqual(table[-1][0], -4)

    def test_reject_stale_apk_and_filtered_test(self):
        apk = self.folder / "app.apk"
        with ZipFile(apk, "w") as z:
            z.writestr("classes2.dex", b"local_app_3_body")
            z.writestr("assets/file", b"local_app_4_body")
        check_marker(apk, "local_app_3_body", r"classes\d*\.dex")
        with self.assertRaises(ValueError):
            check_marker(apk, "local_app_4_body", r"classes\d*\.dex")
        xml = self.folder / "test.xml"
        write(xml, '<testsuite><testcase classname="localrace.MessageTest" name="revision1"/></testsuite>')
        check_test(xml, 1)
        with self.assertRaises(ValueError):
            check_test(xml, 2)
        write(xml, '<testsuite><testcase classname="localrace.MessageTest" name="revision1"><skipped/></testcase></testsuite>')
        with self.assertRaises(ValueError):
            check_test(xml, 1)

    def test_keeps_only_fixed_step_labels_and_times(self):
        self.assertEqual(profile([{"step": ":private kotlin", "seconds": 3, "why": "private"},
                                  {"step": ":private private", "seconds": 1}]), {"kotlin": 3, "other": 1})
