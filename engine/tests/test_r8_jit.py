"""The hosted comparison must fail for a single different byte or diagnostic."""
from contextlib import redirect_stdout
import io
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from r8_jit import C1, DELAYED, compare, jit_flags, outputs


class ShrinkParity(unittest.TestCase):
    def test_jit_selection_detects_mixed_and_partial_policies(self):
        ordinary = [b"java", b"-XX:FreqInlineSize=100", b"-Xmx6g"]
        self.assertEqual(jit_flags(ordinary), ())
        self.assertEqual(jit_flags([*ordinary, *C1]), C1)
        self.assertEqual(jit_flags([*ordinary, *reversed(DELAYED)]), DELAYED)
        for wrong in [DELAYED[:-1], C1 + DELAYED, (b"-XX:TieredStopAtLevel=2",)]:
            self.assertNotIn(jit_flags([*ordinary, *wrong]), [C1, DELAYED, ()])

    def test_archives_and_reports(self):
        with TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            root = Path(tmp)
            files = ["mapping.txt", "r8/r8.json", "r8/mapping.txt", "r8/usage.txt", "profile/28/app.dm"]
            for name in files + ["app.apk", "app.aab"]:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"same")
            for key, name in (("apk", "app.apk"), ("bundle", "app.aab")):
                report = {"ok": True, "signed": True, key: str(root / name), "warnings": []}
                expected = outputs(report, signed=True)
                with self.assertRaises(ValueError):
                    outputs(report, signed=False)
                self.assertEqual(expected, outputs(dict(report, signed=False), signed=False))
                compare(expected, expected, outputs(report, signed=True))
                for part in [name, *files]:
                    (root / part).write_bytes(b"some")
                    with self.subTest(part=part), self.assertRaises(ValueError):
                        compare(expected, expected, outputs(report, signed=True))
                    (root / part).write_bytes(b"same")
                with self.assertRaises(ValueError):
                    compare(expected, expected, outputs(dict(report, warnings=["changed"]), signed=True))

    def test_debug_log_must_be_present_and_vary_in_the_control(self):
        def log(data):
            return {Path("r8/resources.txt"): data}, []

        with redirect_stdout(io.StringIO()):
            compare(log(1), log(2), log(3))
            for control, candidate in ((log(1), log(2)), (log(2), ({}, [])), (({}, []), log(2))):
                with self.assertRaises(ValueError):
                    compare(log(1), control, candidate)
