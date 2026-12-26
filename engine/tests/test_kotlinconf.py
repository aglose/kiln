from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

from kotlinconf_migrate import migrate
from kotlinconf_profile import MESSAGE, PAYLOAD, verify
from kotlinconf_tests import cases


class KotlinConfChecks(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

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
