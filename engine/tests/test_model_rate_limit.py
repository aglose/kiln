"""Exercise the wiring fixture's Gradle retry boundary without Gradle or network access."""
from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

import import_work
from model_rate_limit import rate_limited


POM = "https://repo.maven.apache.org/maven2/org/jetbrains/kotlin/kotlin-stdlib/2.2.10/kotlin-stdlib-2.2.10.pom"
CAUSE = f"""   > Could not resolve org.jetbrains.kotlin:kotlin-stdlib:2.2.10.
     Required by:
         buildscript of root project 'wiring' > com.android.tools.build:gradle:9.3.2
      > Could not resolve org.jetbrains.kotlin:kotlin-stdlib:2.2.10.
         > Could not get resource '{POM}'.
            > Could not GET '{POM}'.
               > Received status code 429 from server: Too Many Requests"""
SUMMARY = "> There are 33 more failures with identical causes."
LIMITED = f"""FAILURE: Build failed with an exception.

* What went wrong:
A problem occurred configuring root project 'wiring'.
> Could not resolve all artifacts for configuration 'classpath'.
{CAUSE}
{SUMMARY}

* Try:
> Run with --stacktrace option to get the stack trace.

BUILD FAILED in 13s
"""


class ModelRateLimit(unittest.TestCase):
    def test_maven_central_classpath_failure(self):
        self.assertTrue(rate_limited(LIMITED))
        self.assertTrue(rate_limited(LIMITED.replace(SUMMARY, "").replace("GET", "HEAD")))
        self.assertTrue(rate_limited(LIMITED.replace(SUMMARY, CAUSE)))

    def test_incomplete_or_mixed_failures(self):
        for log in (
            "", "Received status code 429 from server: Too Many Requests", LIMITED + LIMITED,
            LIMITED.replace("wiring", "other"), LIMITED.replace("classpath", "runtimeClasspath"),
            LIMITED.replace("429", "403"), LIMITED.replace("repo.maven.apache.org", "mirror.example"),
            LIMITED.replace("GET", "POST"), LIMITED.replace(POM, POM + ".sha1", 1),
            LIMITED.replace(SUMMARY, CAUSE.replace("429", "404")),
            LIMITED.replace(SUMMARY, "> Another cause"),
            LIMITED.replace(SUMMARY, "   > Could not resolve g:a:1."),
            LIMITED.replace(CAUSE, "   > Could not resolve g:a:1.\n      > Received status code 429 from server: Too Many Requests"),
            LIMITED.split("* Try:")[0],
        ):
            with self.subTest(log=log):
                self.assertFalse(rate_limited(log))


class Repositories(unittest.TestCase):
    def test_mirror_precedes_central_without_displacing_google(self):
        source = Path(import_work.__file__).read_text()
        mirror = 'maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2/") }'
        order = [name for line in source.splitlines() for name in re.findall(
            r"google\(\)|mavenCentral\(\)|" + re.escape(mirror), line)]
        self.assertEqual(order, ["google()", mirror, "mavenCentral()"] * 2)


class ModelAttempts(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.model = self.root / "model.json"
        self.env = dict(TANDOOR_MODEL=str(self.model), TANDOOR_VARIANT="debug")
        self.command = ["gradle", "tandoorModel", "-q", "--no-configuration-cache",
                        "--parallel", "--max-workers=2", "-I", "model.init.gradle"]
        self.now = 0
        self.enterContext(redirect_stderr(StringIO()))
        self.enterContext(patch.object(import_work.time, "monotonic", side_effect=lambda: self.now))
        self.sleep = self.enterContext(patch.object(import_work.time, "sleep", side_effect=self.advance))
        self.gradle = self.enterContext(patch.object(import_work.subprocess, "run"))

    def advance(self, seconds):
        self.now += seconds

    def run_attempts(self, *responses, duration=10, write_success=True):
        replies = iter(responses)

        def attempt(command, **options):
            self.assertEqual(command, self.command)
            self.assertEqual(options["cwd"], self.root)
            self.assertEqual(options["env"], self.env)
            self.assertEqual(options["timeout"], 360 - self.now)
            self.assertFalse(self.model.exists())
            self.advance(duration)
            code, stderr = next(replies)
            if code or write_success:
                self.model.write_text("partial" if code else "fresh")
            return subprocess.CompletedProcess(command, code, stderr=stderr.encode())

        self.gradle.side_effect = attempt
        import_work.run_model(self.command.copy(), self.root, self.env.copy())

    def test_success_does_not_retry(self):
        self.run_attempts((0, ""))
        self.assertEqual(self.gradle.call_count, 1)
        self.sleep.assert_not_called()

    def test_retries_clear_partial_output_and_consume_one_budget(self):
        self.run_attempts((1, LIMITED), (1, LIMITED), (0, ""))
        self.assertEqual(self.sleep.call_args_list, [call(60), call(120)])
        self.assertEqual([c.kwargs["timeout"] for c in self.gradle.call_args_list], [360, 290, 160])
        self.assertEqual(self.model.read_text(), "fresh")

    def test_no_fourth_attempt(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_attempts(*[(1, LIMITED)] * 3)
        self.assertEqual(self.gradle.call_count, 3)
        self.assertEqual(self.sleep.call_args_list, [call(60), call(120)])

    def test_no_sleep_when_budget_exhausted(self):
        with self.assertRaises((subprocess.TimeoutExpired, subprocess.CalledProcessError)):
            self.run_attempts((1, LIMITED), duration=301)
        self.assertEqual(self.gradle.call_count, 1)
        self.sleep.assert_not_called()

    def test_offline_never_retries(self):
        command = self.command + ["--offline"]
        self.gradle.side_effect = subprocess.CalledProcessError(1, command, stderr=LIMITED.encode())
        with self.assertRaises(subprocess.CalledProcessError):
            import_work.run_model(command, self.root, self.env)
        self.assertEqual(self.gradle.call_count, 1)
        self.sleep.assert_not_called()

    def test_non_rate_failure_stops_even_after_retry(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_attempts((1, LIMITED), (1, "Compilation failed"))
        self.sleep.assert_called_once_with(60)
        self.assertEqual(self.gradle.call_count, 2)

    def test_abnormal_exit_cannot_be_classified_by_stderr(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_attempts((-9, LIMITED))
        self.sleep.assert_not_called()

    def test_stale_destination_refused_before_gradle(self):
        self.model.write_text("stale")
        with self.assertRaises(ValueError):
            import_work.run_model(self.command, self.root, self.env)
        self.gradle.assert_not_called()
        self.assertEqual(self.model.read_text(), "stale")

    def test_success_without_model_cannot_reuse_partial_output(self):
        with self.assertRaises(ValueError):
            self.run_attempts((1, LIMITED), (0, ""), write_success=False)
        self.assertFalse(self.model.exists())
        self.sleep.assert_called_once_with(60)
