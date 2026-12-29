"""Rate limiting can interrupt Gradle or Tandoor's subsequent resolution."""
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

import import_ci
from import_ci import tandoor


GRADLE = ["Gradle failed, and without it Tandoor cannot see the project",
          "Received status code 429 from server: Too Many Requests"]
TANDOOR = ["https://repo.maven.apache.org/maven2/example.jar: the server says 429 Too Many Requests"]
CONTEXT = ("\n  used by :ad-blocking-impl, :ad-blocking-impl@test, :common-test, :common-utils"
           " and 15 more")
POM = "org.example:lib:1: https://repo.maven.apache.org/maven2/lib.pom: the server says 429 Too Many Requests"
GAPS = ["Tandoor would build something else than Gradle here:", "- unexpected difference"]


class ImportRetries(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.start = ["tandoor", "import", "--variant", "playDebug", "--json"]
        self.resume = ["tandoor", "import", "--model", ".tandoor/gradle.json", "--json"]

    def pending(self):
        (self.root / ".tandoor").mkdir()
        for name in (".tandoor/gradle.json", ".tandoor/import-pending", "tandoor.xdl"):
            (self.root / name).touch()

    def check(self, responses, commands, waits):
        failures = [json.dumps({"ok": False, "errors": [{"message": m} for m in messages]})
                    for messages in responses]
        attempts = [subprocess.CompletedProcess([], 1, data) for data in failures]
        with patch.object(import_ci.subprocess, "run", side_effect=attempts) as run, \
                patch.object(import_ci.time, "sleep") as sleep:
            with self.assertRaises(RuntimeError) as error:
                tandoor(self.root, "playDebug", "import")
        self.assertIn(failures[-1], str(error.exception))
        self.assertEqual([c.args[0] for c in run.call_args_list], commands)
        self.assertEqual(sleep.call_args_list, [call(delay) for delay in waits])

    def test_gradle_restarts_before_writing_files(self):
        self.check([GRADLE, GAPS], [self.start, self.start], [60])

    def test_tandoor_resumes_without_rerunning_gradle(self):
        self.pending()
        self.check([TANDOOR, GAPS], [self.start, self.resume], [60])
        self.check([TANDOOR] * 3, [self.start, self.resume, self.resume], [60, 120])

    def test_contextualized_pom_failures_resume_with_the_existing_budget(self):
        self.pending()
        messages = [POM + CONTEXT, POM + "\n  used by :features:weather, org.example:parent:1.0-alpha",
                    POM + "\n  used by :common-test", *TANDOOR]
        self.check([messages, messages, GAPS], [self.start, self.resume, self.resume], [60, 120])

    def test_only_classified_overflow_after_twenty_real_rate_limits(self):
        self.pending()
        diagnostic = POM + ("\n  used by :ad-blocking-api, androidx.databinding:viewbinding:9.5.3, "
                            ":common-utils, :navigation-api and 458 more")
        summary = "and 117 more: the server says 429 Too Many Requests"
        visible = [diagnostic] * 20
        self.check([visible + [summary], GAPS], [self.start, self.resume], [60])
        for errors in ([summary], visible[:-1] + [summary], visible + [diagnostic, summary],
                       [summary] + visible, visible + ["and 117 more"], visible + [summary.replace("117", "0")],
                       visible[1:] + ["checksum mismatch", summary]):
            self.check([errors], [self.start], [])

    def test_mixed_truncated_or_unsupported_diagnostics_never_resume(self):
        self.pending()
        exhausted = POM.replace("the server says 429 Too Many Requests", "HTTP 429 retry budget exhausted")
        for messages in ([POM + CONTEXT, "checksum mismatch"], [POM + CONTEXT, *GAPS], [exhausted + CONTEXT],
                         [POM + CONTEXT] * 20 + ["and 5 more"], ["other error\n" + POM],
                         [POM + CONTEXT + "\n  checksum mismatch"], [POM + "\n  used by :x and 2 more"],
                         [POM + "\n  used by :a, :b, :c, :d, :e"], [POM + "\n  used by unexpected error"],
                         [POM + "\n  used by :x\n  used by :y"], [POM + "\n"], [POM + "\n  unknown"]):
            with self.subTest(messages=messages):
                self.check([messages], [self.start], [])

    def test_structured_gaps_block_resume_even_with_rate_limit_messages(self):
        self.pending()
        failure = json.dumps({"ok": False, "errors": [{"message": POM + CONTEXT}], "gaps": ["mismatch"]})
        with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 1, failure)) as run, \
                patch("import_ci.time.sleep") as sleep:
            with self.assertRaisesRegex(RuntimeError, "mismatch"):
                tandoor(self.root, "playDebug", "import")
            run.assert_called_once()
            sleep.assert_not_called()

    def test_strict_release_import_resumes_and_returns_the_actual_report(self):
        self.pending()
        report = {"ok": True, "variant": "fdroidRelease", "gaps": [], "order": []}
        failed = {"ok": False, "errors": [{"message": TANDOOR[0]}]}
        attempts = [subprocess.CompletedProcess([], 1, json.dumps(failed)),
                    subprocess.CompletedProcess([], 0, json.dumps(report))]
        with patch("subprocess.run", side_effect=attempts) as run, patch("import_ci.time.sleep") as sleep:
            self.assertEqual(tandoor(self.root, "fdroidRelease", "import"), report)
        self.assertEqual([c.args[0] for c in run.call_args_list], [
            ["tandoor", "import", "--variant", "fdroidRelease", "--json"],
            ["tandoor", "import", "--model", ".tandoor/gradle.json", "--json"]])
        sleep.assert_called_once_with(60)

    def test_import_with_accepted_gaps_keeps_the_flag_when_retried(self):
        report = {"ok": True, "gaps": ["known"], "order": []}

        def reply(messages):
            return subprocess.CompletedProcess([], 1, json.dumps(
                {"ok": False, "errors": [{"message": m} for m in messages]}))

        # Gradle is limited first. The restarted import then writes its files
        # and is limited while Tandoor resolves, so it resumes from the model.
        attempts = iter([lambda: reply(GRADLE), lambda: (self.pending(), reply([POM + CONTEXT]))[1],
                         lambda: subprocess.CompletedProcess([], 0, json.dumps(report))])
        with patch("subprocess.run", side_effect=lambda *a, **k: next(attempts)()) as run, \
                patch("import_ci.time.sleep") as sleep:
            self.assertEqual(tandoor(self.root, "demoDebug", "import", "--accept-gaps"), report)
        self.assertEqual([c.args[0] for c in run.call_args_list], [
            ["tandoor", "import", "--accept-gaps", "--variant", "demoDebug", "--json"],
            ["tandoor", "import", "--accept-gaps", "--variant", "demoDebug", "--json"],
            ["tandoor", "import", "--accept-gaps", "--model", ".tandoor/gradle.json", "--json"]])
        self.assertEqual(sleep.call_args_list, [call(60), call(120)])

    def test_strict_import_exhaustion_and_non_import_failures_are_fatal(self):
        self.pending()
        for command, attempts in [("import", 3), ("build", 1)]:
            failure = json.dumps({"ok": False, "errors": [{"message": TANDOOR[0]}]})
            with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 1, failure)) as run, \
                    patch("import_ci.time.sleep") as sleep:
                with self.assertRaisesRegex(RuntimeError, "429 Too Many Requests"):
                    tandoor(self.root, "fdroidRelease", command)
                self.assertEqual(run.call_count, attempts)
                self.assertEqual(sleep.call_count, attempts - 1)

    def test_only_resume_an_incomplete_import(self):
        self.check([TANDOOR], [self.start], [])
        self.pending()
        self.check([GRADLE], [self.start], [])
        (self.root / "tandoor.lock").touch()
        self.check([TANDOOR], [self.start], [])

    def test_do_not_retry_unrelated_errors(self):
        self.pending()
        for messages in (GAPS, TANDOOR + ["checksum mismatch"], ["server unavailable"], []):
            self.check([messages], [self.start], [])


if __name__ == "__main__":
    unittest.main()
