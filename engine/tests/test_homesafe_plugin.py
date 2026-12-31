from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from homesafe_plugin import MODULES, OUTPUT, PLUGIN, STEPS, overlay, restored, table, written


class PluginTest(unittest.TestCase):
    def test_overlay_names_the_folder_once(self):
        for declared in (False, True):
            with self.subTest(declared=declared), TemporaryDirectory() as directory:
                root = Path(directory)
                for module in MODULES:
                    (root / module).mkdir(parents=True)
                    (root / module / "tandoor.xdl").write_text('kmpLibrary {\n  kotlin { compilerArguments ["-Xexpect-actual-classes"] }\n}\n')
                overlay(root, b"jar", root / "reports", declared)
                text = (root / "features/fitness/tandoor.xdl").read_text()
                self.assertEqual(text.count(OUTPUT), 1)
                self.assertEqual(f'outputs ["{OUTPUT}"]' in text, declared)
                self.assertEqual(f"{OUTPUT}={root}/reports/features/fitness" in text, not declared)
                self.assertIn(f'["-Xexpect-actual-classes", "-Xcompiler-plugin-order={PLUGIN}>', text)
                with self.assertRaises(ValueError):
                    overlay(root, b"jar", root / "reports", declared)

    def test_every_module_needs_its_one_report(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            for module in MODULES:
                (root / module).mkdir(parents=True)
                (root / module / "stability-info.json").write_text(module)
            self.assertEqual(len(set(written(root, root, False).values())), len(MODULES))
            (root / "kit/other").write_text("x")
            with self.assertRaises(ValueError):
                written(root, root, False)

    def test_only_a_declared_plugin_may_be_restored(self):
        steps = lambda why: [dict(step=s, why=why) for s in STEPS] + [dict(step=":core-model kotlin", why="restored from the action cache")]
        hit, miss = steps("restored from the action cache"), steps("first time")
        self.assertEqual((restored(miss, False, False), restored(miss, True, True), restored(hit, True, False)), (1, 1, len(STEPS) + 1))
        for wrong in ((hit, False, False), (hit, True, True), (miss, True, False), (hit[1:], True, False)):
            with self.assertRaises(ValueError):
                restored(*wrong)

    def test_changes_are_medians_of_pairs(self):
        row = lambda name, first, seconds: dict(setting=name, first=first, seconds=seconds, restored=2, steps=[1, 2, 3])
        rows = [row(n, True, 50) for n in ("baseline", "undeclared", "declared")]
        for a, b, c in ((40, 40, 20), (80, 88, 20), (40, 36, 24)):
            rows += [row("baseline", False, a), row("undeclared", False, b), row("declared", False, c)]
        lines = table(rows).splitlines()
        self.assertEqual(lines[4], "|declared|50|20 / 20 / 24|-50.0%|2 of 3|")
        self.assertIn("|+0.0%|", lines[3])


if __name__ == "__main__":
    unittest.main()
