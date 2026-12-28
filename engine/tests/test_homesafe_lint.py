from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from homesafe_lint import check_lint, findings


class LintParity(unittest.TestCase):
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
            ref, app = Path(tmp) / "ref", Path(tmp) / "app"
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

            def check():
                check_lint(ref, app, {}, lambda *a: None,
                           lambda *a: {"reports": [{"ok": True, "files": [str(tandoor)]}]}, RuntimeError)

            check()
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
