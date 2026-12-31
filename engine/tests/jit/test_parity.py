import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from parity import compare, outputs


class Parity(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.work = self.root / "app/.tandoor"
        self.work.mkdir(parents=True)
        for name in ("app.apk", "app.aab", "mapping.txt", "A.class", "A.kotlin_module", "classes.dex", "lint.xml"):
            (self.work / name).write_bytes(b"initial")
        (self.root / "stability").mkdir()
        (self.root / "stability/report.json").write_bytes(b"initial")
        self.report = dict(ok=True, warnings=[], apk=".tandoor/app.apk", bundle=".tandoor/app.aab",
                           reports=[dict(module="app", text="ok", ok=True, files=[".tandoor/lint.xml"])])

    def read(self, case):
        return outputs(self.root, case, json.dumps(self.report))

    def test_bytes(self):
        for case, path in [("debug", "app.apk"), ("bundle", "app.aab"), ("optimized", "mapping.txt"),
                           ("lint", "lint.xml"), ("stability", "../../stability/report.json"),
                           ("debug", "A.class"), ("debug", "A.kotlin_module"), ("debug", "classes.dex")]:
            with self.subTest(case=case, path=path):
                baseline = self.read(case)
                compare(baseline, self.read(case))
                (self.work / path).write_bytes(b"changed")
                with self.assertRaises(ValueError):
                    compare(baseline, self.read(case))
                (self.work / path).write_bytes(b"initial")

    def test_missing_mapping(self):
        (self.work / "mapping.txt").unlink()
        with self.assertRaises(ValueError):
            self.read("optimized")

    def test_warnings(self):
        baseline = self.read("debug")
        self.report["warnings"].append("synthetic")
        with self.assertRaisesRegex(ValueError, "^different warnings$"):
            compare(baseline, self.read("debug"))
