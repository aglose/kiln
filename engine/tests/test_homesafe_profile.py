"""Exercise the paired benchmark without a private checkout or build tools."""
import json
from pathlib import Path
import unittest
from unittest.mock import patch

import homesafe_profile as bench


class ProfileTest(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.outputs = []
        self.report = dict(ok=True, signed=True, apk=".tandoor/debug/androidApp/androidApp-debug.apk",
                           steps=[dict(step=":a kotlin", seconds=2), dict(step=":b kotlin", seconds=1.5)])

    def fake(self, root, env, args, stage):
        if stage == "export revision":
            self.assertEqual(args[-1], bench.REVISION)
            return
        if stage == "unpack revision":
            (root / "tandoor.lock").write_text("fixture")
            return
        self.calls.append(stage)
        self.assertNotIn("GRADLE_ENCRYPTION_KEY", env)
        self.assertEqual(env["TANDOOR_CACHE"], "off")
        self.assertIn("--offline", args)
        relative = "androidApp/build/outputs/apk/debug/debug.apk" if stage == "gradle" else self.report["apk"]
        if stage == "gradle":
            output = root / "build/reports/profile/profile-synthetic.html"
            output.parent.mkdir(parents=True)
            output.write_text("<tr><td>:a</td><td>5s</td><td>(total)</td></tr>"
                              "<tr><td>:a:compileAndroidMain</td><td>1m2.500s</td><td></td></tr>")
        apk = root / relative
        self.outputs.append(apk)
        apk.parent.mkdir(parents=True)
        apk.write_bytes(b"fixture")
        return json.dumps(self.report).encode()

    def measure(self, rounds):
        with patch.object(bench, "run", self.fake), patch.object(bench.shutil, "which", return_value=__file__), \
                patch.dict(bench.os.environ, JAVA_HOME="/jdk"):
            return bench.profile(Path("."), rounds)

    def test_alternates_order_and_checks_each_pair(self):
        with patch.object(bench, "compare") as compare:
            result = self.measure(2)
        self.assertEqual(self.calls, ["gradle", "tandoor", "tandoor", "gradle"])
        self.assertEqual(compare.call_count, 2)
        self.assertEqual(result["samples"][0]["summed_step_seconds"], {"compile": 62.5})
        self.assertEqual(result["samples"][1]["summed_step_seconds"], {"kotlin": 3.5})
        self.assertEqual(len(set(self.outputs)), 4)
        self.assertFalse(any(p.exists() for p in self.outputs))

    def test_parity_failure_discards_results(self):
        with patch.object(bench, "compare", side_effect=bench.Blocked("APK mismatch")):
            with self.assertRaisesRegex(bench.Blocked, "APK mismatch"):
                self.measure(2)
        self.assertEqual(len(self.calls), 2)

    def test_unsigned_output_fails(self):
        self.report["signed"] = False
        with self.assertRaisesRegex(bench.Blocked, "locked build"):
            self.measure(1)

    def test_requires_positive_round_count(self):
        with self.assertRaises(ValueError):
            self.measure(0)
