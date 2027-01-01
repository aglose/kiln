"""Logic of the Buck2 adapter, without Buck2."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import buck2
from fixture import HERE, KOTLIN, MODULES, generate, read_lock, write



class Buck2Files(unittest.TestCase):
    def test_kotlin_row_is_added_once(self):
        table = '_KOTLIN_JARS = {\n    "2.4.21": {\n    },\n}\n'
        changed = buck2.add_kotlin(table)
        self.assertEqual(len(buck2.KOTLIN_JARS), changed.count(" = _KotlinJar(") + changed.count(": _KotlinJar("))
        self.assertIn('    "2.4.21": {', changed)
        for unexpected in (changed, "", table * 2):
            with self.assertRaises(ValueError):
                buck2.add_kotlin(unexpected)

    def test_rule_writes_starlark(self):
        self.assertEqual(buck2.rule("x", name="a", srcs='=glob(["*.kt"])', deps=[], split=True, level=24),
                         'x(\n    name = "a",\n    srcs = glob(["*.kt"]),\n    split = True,\n    level = 24,\n)\n')

    def test_every_module_and_library_has_its_target(self):
        with TemporaryDirectory() as temp:
            root = Path(temp) / "app"
            generate(root)
            rows = [dict(r, file="third_party/libs/" + r["id"].replace(":", ".") + Path(r["file"]).suffix) for r in read_lock(HERE / "tandoor.lock")]
            write(root / "third_party/libraries.json", json.dumps(rows))
            write(root / "prelude/toolchains/demo.bzl", 'dex(\n    name = "dex",\n)\n')
            buck2.build_files(root)
            libraries = (root / "third_party/BUCK").read_text()
            for row in rows:
                self.assertEqual(1, libraries.count(f'    name = "{buck2.target(row["id"])}",\n'), row["id"])
            for name, module in MODULES.items():
                text = (root / name / "BUCK").read_text()
                for dep in module["deps"]:
                    self.assertIn(f'"//{dep}:{dep}"', text)
                self.assertEqual(module["kind"] in ("app", "compose"), "//third_party:compose" in text)
                self.assertEqual(module["kind"] != "jvm", "android_resource(" in text)
            self.assertIn(KOTLIN, libraries)
            before = (root / "app/BUCK").read_bytes()
            buck2.build_files(root)
            self.assertEqual(before, (root / "app/BUCK").read_bytes())


if __name__ == "__main__":
    unittest.main()
