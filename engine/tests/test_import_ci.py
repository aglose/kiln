"""Rate limiting can interrupt Gradle or Kiln's subsequent resolution."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

import import_ci


GRADLE = ["Gradle failed, and without it Kiln cannot see the project",
          "Received status code 429 from server: Too Many Requests"]
KILN = ["https://repo.maven.apache.org/maven2/example.jar: the server says 429 Too Many Requests"]
GAPS = ["Kiln would build something else than Gradle here:", "- unexpected difference"]


class ImportRetries(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.start = call(self.root, "import", "--variant", "playDebug", advice=None)
        self.resume = call(self.root, "import", "--model", ".kiln/gradle.json", advice=None)

    def pending(self):
        (self.root / ".kiln").mkdir()
        for name in (".kiln/gradle.json", ".kiln/import-pending", "kiln.xdl"):
            (self.root / name).touch()

    def check(self, responses, commands, waits):
        with patch.object(import_ci, "refused", side_effect=responses) as run, \
                patch.object(import_ci.time, "sleep") as sleep:
            self.assertEqual(import_ci.import_variant(self.root, "playDebug"), responses[-1])
        self.assertEqual(run.call_args_list, commands)
        self.assertEqual(sleep.call_args_list, [call(delay) for delay in waits])

    def test_gradle_restarts_before_writing_files(self):
        self.check([GRADLE, GAPS], [self.start, self.start], [60])

    def test_kiln_resumes_without_rerunning_gradle(self):
        self.pending()
        self.check([KILN, GAPS], [self.start, self.resume], [60])
        self.check([KILN] * 3, [self.start, self.resume, self.resume], [60, 120])

    def test_only_resume_an_incomplete_import(self):
        self.check([KILN], [self.start], [])
        self.pending()
        self.check([GRADLE], [self.start], [])
        (self.root / "kiln.lock").touch()
        self.check([KILN], [self.start], [])

    def test_do_not_retry_unrelated_errors(self):
        self.pending()
        for messages in (GAPS, KILN + ["checksum mismatch"], ["server unavailable"], []):
            self.check([messages], [self.start], [])


if __name__ == "__main__":
    unittest.main()
