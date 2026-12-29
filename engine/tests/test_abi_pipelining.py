"""Check fixture repositories and retry only locks throttled by HTTP 429."""
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

from abi_pipelining import lock, project


THROTTLED = ("org.jetbrains.kotlin:kotlin-stdlib:2.4.21: https://repo.maven.apache.org/maven2/stdlib.pom"
             ": the server says 429 Too Many Requests\n  used by :api, :app, :lib, :mixed")


def failed(*messages):
    errors = [{"message": message} for message in messages]
    return subprocess.CompletedProcess(["tandoor", "lock", "--json"], 1, json.dumps(dict(ok=False, errors=errors)))


class LockRetries(unittest.TestCase):
    def test_mirror_precedes_central_without_displacing_google(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            project(root)
            config = (root / "tandoor.xdl").read_text()
            self.assertIn('repositories [:google, "https://maven-central.storage-download.googleapis.com/maven2/", '
                          ':mavenCentral]', config)

    def check(self, results, delays, *, succeeds=False):
        with patch("abi_pipelining.subprocess.run", side_effect=results) as run, \
                patch("abi_pipelining.time.sleep") as sleep, patch("builtins.print"):
            if succeeds:
                lock(Path("project"))
            else:
                with self.assertRaises(subprocess.CalledProcessError):
                    lock(Path("project"))
        self.assertEqual([c.args[0] for c in run.call_args_list], [["tandoor", "lock", "--json"]] * len(results))
        self.assertEqual(sleep.call_args_list, [call(delay) for delay in delays])

    def test_recover_from_throttling(self):
        success = subprocess.CompletedProcess([], 0, "")
        self.check([failed(THROTTLED), success], [60], succeeds=True)

    def test_exhaustion_still_fails(self):
        self.check([failed(THROTTLED)] * 3, [60, 120])

    def test_mixed_or_unrelated_failures_do_not_retry(self):
        for result in (failed(), failed("not found"), failed(THROTTLED, "checksum mismatch"),
                       failed(THROTTLED + "\nchecksum mismatch")):
            self.check([result], [])
