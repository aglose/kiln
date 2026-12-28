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
