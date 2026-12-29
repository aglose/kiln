import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from homesafe_lint import check_lint, findings, lint_modules


def model():
    app = dict(path=":androidApp", kind="androidApplication", variant="debug",
               android={"lint": {"dependencies": True}},
               compile=[{"module": ":lib"}],
               runtime=[{"module": ":lib"}, {"lib": "example:lib:1"}, {"module": ":lib:clean"}])
    return dict(variant="debug", modules=[app, {"path": ":lib"}, {"path": ":lib:clean"}, {"path": ":unused"}])


class LintParity(unittest.TestCase):
    def test_use_only_the_resolved_debug_runtime_projects(self):
        self.assertEqual(lint_modules(model()), {":androidApp", ":lib", ":lib:clean"})
        for invalid in ({"module": ":lib"}, {"module": ":unknown"}, {"unresolved": "dependency"},
                        {"module": ":lib", "lib": "example:lib:1"}, {}):
            data = model()
            data["modules"][0]["runtime"].append(invalid)
            with self.assertRaises(ValueError):
                lint_modules(data)
        for invalid in ({"variant": "release"}, {"runtime": None}, {"runtime": []},
                        {"android": {"lint": {"dependencies": False}}}):
            data = model()
            data["modules"][0].update(invalid)
            with self.assertRaises(ValueError):
                lint_modules(data)

    def test_isolated_baseline_totals_match_combined_report(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            def summary(name, message):
                path = root / name
                path.write_text(f'<issues><issue id="LintBaseline" severity="Hint" message="{message}"/></issues>')
                return path
            expected = findings(root, [summary("app", "124 errors, 42 warnings and 3 hints were filtered out")])
            actual = findings(root, [summary("lib1", "120 errors and 40 warnings were filtered out"),
                                     summary("lib2", "4 errors, 2 warnings and 3 hints were filtered out")])
            self.assertEqual(expected, actual)

    def test_baseline_and_dependency_findings_are_part_of_parity(self):
        with TemporaryDirectory() as tmp:
            ref, app = Path(tmp).resolve() / "ref", Path(tmp).resolve() / "app"
            gradle = ref / "androidApp/build/reports/lint-results-debug.xml"
            tandoor = app / ".tandoor/debug/androidApp/lint/results.xml"
            for root, report in ((ref, gradle), (app, tandoor)):
                report.parent.mkdir(parents=True)
                (root / "androidApp").mkdir(exist_ok=True)
                (root / "androidApp/lint-baseline.xml").write_text("<issues/>")
                report.write_text(f"""<issues>
                  <issue id="LintBaseline" severity="Hint" message="2 warnings were filtered out"/>
                  <issue id="Rule" severity="Warning" message="Check {root}/lib/src/File.kt"><location file="{root}/lib/src/File.kt" line="5" column="2"/></issue>
                </issues>""")

            model_file = app / ".tandoor/gradle.json"
            model_file.write_text(json.dumps(model()))
            rows = [dict(module=":androidApp", ok=True, files=[str(tandoor)])]
            for name in (":lib", ":lib:clean"):
                path = app / ".tandoor/debug" / name[1:].replace(":", "/") / "lint/results.xml"
                path.parent.mkdir(parents=True)
                path.write_text("<issues/>")
                rows.append(dict(module=name, ok=True, files=[str(path.relative_to(app))]))

            def check(**changes):
                result = dict(ok=True, vital=False, reports=rows)
                result.update(changes)
                check_lint(ref, app, {}, lambda *a: None, lambda *a: result, RuntimeError)

            check()
            for bad in (dict(ok=1), dict(vital=True), dict(vital=None),
                        dict(reports=rows[:2]), dict(reports=rows + [rows[1]]),
                        dict(reports=rows[:2] + [dict(rows[2], module=":unused")]),
                        dict(reports=rows[:2] + [dict(rows[2], ok=False)]),
                        dict(reports=[rows[0], dict(rows[1], files=rows[2]["files"]),
                                      dict(rows[2], files=rows[1]["files"])])):
                with self.assertRaisesRegex(RuntimeError, "invalid or failing XML evidence"):
                    check(**bad)
            model_file.write_text('{"private": "value"}')
            with self.assertRaisesRegex(RuntimeError, "^lint: incomplete Gradle model$"):
                check()
            model_file.write_text(json.dumps(model()))
            alias = app / "alias.xml"
            alias.symlink_to(tandoor)
            with self.assertRaisesRegex(RuntimeError, "invalid or failing XML evidence"):
                check(reports=[dict(rows[0], files=[str(alias)]), *rows[1:]])
            xml = tandoor.read_text()
            tandoor.write_text(xml.replace("2 warnings", "1 warning").replace("Check ", "Private "))
            with self.assertRaisesRegex(RuntimeError, r"only_gradle=2 \(active=1 baseline_errors=0 baseline_warnings=1 baseline_hints=0\)") as failure:
                check()
            self.assertNotIn("Private", str(failure.exception))
            self.assertNotIn(str(app), str(failure.exception))
            for old, new in (("2 warnings", "1 warning"), ("Rule", "Other"), ("lib/", "other/"),
                             ('column="2"', 'column="3"'), ("Check ", "Different "), ("Warning", "Invalid"),
                             ('line="5"', 'line="6"'), ("Warning", "Error"), ("LintBaseline", "Other")):
                tandoor.write_text(xml.replace(old, new))
                with self.assertRaisesRegex(RuntimeError, "lint:"):
                    check()
            tandoor.write_text(xml)
            (app / "androidApp/lint-baseline.xml").write_text("changed")
            with self.assertRaisesRegex(RuntimeError, "baseline changed"):
                check()

    def test_multi_location_findings_preserve_order_and_columns(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            a, b = root / "gradle.xml", root / "tandoor.xml"
            for report, prefix in ((a, ""), (b, str(root) + "/")):
                report.write_text(f"""<issues>
                  <issue id="LintBaseline" severity="Hint" message="1 error was filtered out"/>
                  <issue id="DuplicateIds" severity="Warning" message="Duplicate id in {prefix}features/home/src/main/res/layout/a.xml">
                    <location file="{prefix}features/home/src/main/res/layout/a.xml" line="10" column="5"/>
                    <location file="{prefix}features/home/src/main/res/layout/b.xml" line="12" column="7"/>
                  </issue>
                </issues>""")
            # Relative paths in gradle.xml resolve against root/androidApp, so make gradle.xml use ../features/...
            a.write_text(a.read_text().replace('file="features/', 'file="../features/'))
            self.assertEqual(findings(root, [a]), findings(root, [b]))
            original = b.read_text()
            b.write_text(original.replace('column="7"', 'column="8"'))
            self.assertNotEqual(findings(root, [a]), findings(root, [b]))
            locations = [line for line in original.splitlines() if "<location " in line]
            b.write_text(original.replace("\n".join(locations), "\n".join(reversed(locations))))
            self.assertNotEqual(findings(root, [a]), findings(root, [b]))
