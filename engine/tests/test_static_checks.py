"""Exercise the CI entry point with a local wrapper and plain Gradle output."""
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


HELPER = Path(__file__).resolve().with_name("static_checks.py")


class StaticChecks(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def wrapper(self, output, status=0):
        script = self.root / "gradlew"
        script.write_text(f"""#!/usr/bin/env python3
import json, sys
with open("arguments.json", "w") as f:
    json.dump(sys.argv[1:], f)
print({output!r})
sys.exit({status})
""")
        script.chmod(0o755)

    def check(self, *args):
        return subprocess.run([sys.executable, HELPER, *args], cwd=self.root,
                              capture_output=True, text=True, timeout=15)

    def test_direct_paths_allow_executed_and_cached(self):
        tasks = [":app:detekt", ":app:spotlessTextCheck", ":lib:ktlintMainSourceSetCheck"]
        self.wrapper("""> Task :app:detekt
> Task :app:spotlessTextCheck UP-TO-DATE
> Task :lib:ktlintMainSourceSetCheck FROM-CACHE
> Task :unrelated SKIPPED""")
        result = self.check(*tasks)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads((self.root / "arguments.json").read_text()),
                         ["--console=plain", "--continue", *tasks])

    def test_custom_selectors_keep_options_and_propagate_wrapper_failure(self):
        self.wrapper("> Task :app:detekt\nBUILD FAILED", status=7)
        result = self.check(":app:detekt", "--", "detektFull", "-Pname=two words")
        self.assertEqual(result.returncode, 7)
        self.assertIn("BUILD FAILED", result.stdout)
        self.assertEqual(json.loads((self.root / "arguments.json").read_text()),
                         ["--console=plain", "--continue", "detektFull", "-Pname=two words"])

    def test_successful_aggregate_cannot_hide_missing_or_skipped_checks(self):
        self.wrapper("""> Task :app:detektFull
> Task :lib:detekt
> Task :app:spotlessCheck SKIPPED
> Task :app:ktlintCheck NO-SOURCE
> Task :app:custom UNKNOWN
> Task :check
BUILD SUCCESSFUL""")
        result = self.check(":app:detekt", ":app:spotlessCheck", ":app:ktlintCheck",
                            ":app:custom", "--", "check")
        self.assertNotEqual(result.returncode, 0)
        for message in (":app:detekt was missing", ":app:spotlessCheck was SKIPPED",
                        ":app:ktlintCheck was NO-SOURCE", ":app:custom was UNKNOWN"):
            self.assertIn(message, result.stderr)

    def test_later_output_cannot_hide_an_unsuccessful_outcome(self):
        self.wrapper("> Task :app:detekt SKIPPED\n> Task :app:detekt")
        result = self.check(":app:detekt")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("SKIPPED", result.stderr)

    def test_missing_wrapper(self):
        result = self.check(":app:detekt")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("./gradlew", result.stderr)

    def test_invalid_requests_do_not_start_gradle(self):
        self.wrapper("> Task :app:detekt")
        for args in [(), ("detekt",), (":app::detekt",), ("--", "check"), (":app:detekt", "--")]:
            with self.subTest(args=args):
                result = self.check(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("usage", result.stderr)
                self.assertFalse((self.root / "arguments.json").exists())

    def test_nested_modules_and_duplicate_required_paths(self):
        self.wrapper("""> Task :feature:settings:detekt\r
> Task :core:ui:ktlintMainSourceSetCheck FROM-CACHE   \r
> Task :feature:settings:detekt UP-TO-DATE\r
""")
        result = self.check(":feature:settings:detekt", ":feature:settings:detekt",
                            ":core:ui:ktlintMainSourceSetCheck", "--", "check")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_prefix_similar_tasks_neither_satisfy_nor_poison_required_tasks(self):
        self.wrapper("""> Task :app:detekt
> Task :app:detektMain SKIPPED
> Task :app:spotlessCheckFull
""")
        result = self.check(":app:detekt", ":app:spotlessCheck", "--", "check")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn(":app:detekt was", result.stderr)
        self.assertIn(":app:spotlessCheck was missing", result.stderr)

    def test_failed_outcome_is_rejected_even_if_wrapper_exits_zero(self):
        self.wrapper("> Task :app:detekt FAILED\n> Task :lib:ktlintCheck UP-TO-DATE\n> Task :lib:ktlintCheck NO-SOURCE")
        result = self.check(":app:detekt", ":lib:ktlintCheck")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(":app:detekt was FAILED", result.stderr)
        self.assertIn(":lib:ktlintCheck was NO-SOURCE", result.stderr)

    def test_non_utf8_gradle_output_does_not_crash(self):
        script = self.root / "gradlew"
        script.write_text("""#!/usr/bin/env python3
import sys
sys.stdout.buffer.write(b"noise \\xff\\xfe line\\n> Task :app:detekt\\n")
""")
        script.chmod(0o755)
        result = self.check(":app:detekt")
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
