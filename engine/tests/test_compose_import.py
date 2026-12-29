"""Exercise the Compose fixture's Gradle failure paths without a network or SDK."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import subprocess
import unittest
from unittest.mock import call, patch

import compose_import


MISSING = "Plugin [id: 'org.jetbrains.kotlin.multiplatform'] was not found in any of the following sources:"


class ComposeRepositories(unittest.TestCase):
    def test_mirror_precedes_central_for_plugins_and_dependencies(self):
        plugins, dependencies = compose_import.SETTINGS.splitlines()[:2]
        for line in (plugins, dependencies):
            self.assertLess(line.index(compose_import.CENTRAL_MIRROR), line.index("mavenCentral()"))
            self.assertLess(line.index("mavenCentral()"), line.index("google()"))
        self.assertLess(plugins.index("google()"), plugins.index("gradlePluginPortal()"))
        self.assertNotIn("gradlePluginPortal()", dependencies)

    def test_import_requires_mirror_before_central_even_when_wrapped(self):
        mirror = f'"{compose_import.CENTRAL_MIRROR}"'
        compose_import.check_repositories(f'repositories [\n  {mirror},\n  :mavenCentral,\n  :google\n]')
        for entries in (f':mavenCentral, {mirror}, :google', ':mavenCentral, :google', f'{mirror}, :google'):
            with self.subTest(entries=entries), self.assertRaises(AssertionError):
                compose_import.check_repositories(f'repositories [{entries}]')


class ComposeResolution(unittest.TestCase):
    def setUp(self):
        self.output = StringIO()
        self.enterContext(redirect_stdout(self.output))
        self.run_gradle = self.enterContext(patch.object(compose_import.subprocess, "run"))
        self.sleep = self.enterContext(patch.object(compose_import.time, "sleep"))

    def generate(self, *outputs):
        self.run_gradle.side_effect = [
            subprocess.CompletedProcess(["./gradlew"], 1 if log else 0, stdout=log) for log in outputs
        ]
        compose_import.generate_resources(Path("fixture"))

    def test_normal_success_uses_cached_resolution(self):
        self.generate("")
        self.run_gradle.assert_called_once_with(
            ["./gradlew", ":shared:jvmJar", ":shared:generateActualResourceCollectorsForAndroidMain",
             "--no-configuration-cache", "-q"],
            cwd=Path("fixture"), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        self.sleep.assert_not_called()

    def test_transient_failure_then_success(self):
        self.generate("Could not resolve dependency. Received status code 429", "")
        self.sleep.assert_called_once_with(30)
        self.assertEqual(self.run_gradle.call_count, 2)
        self.assertIn("HTTP 429", self.output.getvalue())

    def test_cached_missing_plugin_forces_refresh_only_on_final_attempt(self):
        self.generate(MISSING, MISSING, "")
        self.assertEqual(self.sleep.call_args_list, [call(30), call(60)])
        first, second, last = [attempt.args[0] for attempt in self.run_gradle.call_args_list]
        self.assertEqual(first, second)
        self.assertEqual(last, first[:-1] + ["--refresh-dependencies", "--no-daemon", "--info"])

    def test_terminal_error_never_retried(self):
        for output in ("Compilation failed", "Could not resolve artifact: Received status code 403"):
            with self.subTest(output=output), self.assertRaises(subprocess.CalledProcessError):
                self.generate(output)
        self.assertEqual(self.run_gradle.call_count, 2)
        self.sleep.assert_not_called()

    def test_quiet_compilation_failure_retains_bounded_diagnostics(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.generate("old output" + "." * 3100 + "Use.kt: unresolved reference\nCompilation failed")
        self.assertIn("Use.kt: unresolved reference", self.output.getvalue())
        self.assertNotIn("old output", self.output.getvalue())
        self.sleep.assert_not_called()

    def test_verbose_repository_fallback_does_not_mask_compilation_failure(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.generate(MISSING, MISSING, "private URL HTTP/1.1 404\nFAILURE: Compilation error in :shared")
        self.assertIn("compilation failed", self.output.getvalue())
        self.assertNotIn("404", self.output.getvalue())
        self.assertNotIn("private", self.output.getvalue())

    def test_exhausted_retries_fail_with_sanitized_status(self):
        with self.assertRaises(subprocess.CalledProcessError) as error:
            self.generate(MISSING, "Connection reset", "private URL [HTTP HTTP/1.1 503 Service Unavailable]")
        self.assertEqual(self.run_gradle.call_count, 3)
        self.assertEqual(self.sleep.call_args_list, [call(30), call(60)])
        self.assertIn("HTTP 503", self.output.getvalue())
        self.assertNotIn("private", self.output.getvalue() + str(error.exception))
        self.assertNotIn("org.jetbrains", self.output.getvalue())
