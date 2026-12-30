import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from homesafe_device_bench import MODULES, hashes, settings, timeline


class DeviceBenchTest(unittest.TestCase):
    def test_both_phases_balance_the_first_engine_and_reverse_each_pair(self):
        for shard in (0, 2):
            self.assertEqual(settings(shard), ["baseline", "harness", "harness", "baseline"])
            self.assertEqual(settings(shard + 1), ["harness", "baseline", "baseline", "harness"])

    def test_trace_only_keeps_numbered_test_steps_in_time_order(self):
        with TemporaryDirectory() as directory:
            trace = Path(directory) / "trace"
            trace.write_text("1 9 :hidden kotlin\n2 10 :app@androidTest step hidden\n" +
                             "".join(f"{i + 20} 17 :{m}@androidTest apk\n" for i, m in enumerate(MODULES)) +
                             "3 10 :app@androidTest R dex\n")
            rows = timeline(trace)
            self.assertEqual(rows[0], [MODULES.index("app"), "R dex", 3, 10])
            self.assertEqual(len(rows), len(MODULES) + 1)
            self.assertNotIn("hidden", json.dumps(rows))
            trace.write_text("")
            with self.assertRaises(ValueError):
                timeline(trace)

    def test_all_apks_in_argument_order(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            reports = []
            for module in MODULES:
                apk = root / (module + "@androidTest") / "test.apk"
                apk.parent.mkdir()
                apk.write_bytes(module.encode())
                reports.append(dict(ok=True, testApk=str(apk)))
            app = root / "app.apk"
            app.write_bytes(b"application")
            reports[MODULES.index("androidApp")].update(apk=str(app), orchestrator=True, helperApks=["a", "b"])
            expected = hashes(root, json.dumps(reports))
            self.assertEqual(len(set(expected)), len(MODULES) + 1)
            for invalid in (reports[:-1], reports[::-1], reports + reports[:1]):
                with self.assertRaises(ValueError):
                    hashes(root, json.dumps(invalid))
            apk.write_bytes(b"changed")
            self.assertNotEqual(hashes(root, json.dumps(reports)), expected)
