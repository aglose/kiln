"""Exercise the hosted comparison using only synthetic output files."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import homesafe_edits as edits


class OptimizedEdits(unittest.TestCase):
    def test_only_hosted(self):
        with patch.dict("os.environ", {}, clear=True), patch.object(edits, "measure") as measure:
            with self.assertRaises(ValueError):
                edits.main(0)
            measure.assert_not_called()

    def exercise(self, change=None):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        work = Path(temp.name).resolve()
        measured = []

        def fake(root, env, command, phase):
            if phase == "revision":
                return edits.REVISION.encode()
            if phase == "archive":
                return
            if phase == "unpack":
                (root / "tandoor.lock").write_bytes(b"locked")
                (root / "androidApp/src/main/kotlin").mkdir(parents=True)
                return
            is_edit = (root / "androidApp/src/main/kotlin/BenchProbe.kt").is_file()
            self.assertEqual(is_edit, phase != "cold")
            self.assertEqual("--offline" in command, phase != "prepare")
            self.assertEqual((env["TANDOOR_CACHE"], env["TANDOOR_THREADS"], env["TANDOOR_HEAP"]), ("off", "4", "6g"))
            folder = root / ".tandoor" / edits.VARIANT / "androidApp"
            folder.mkdir(parents=True, exist_ok=True)
            apk = folder / f"androidApp-{edits.VARIANT}.apk"
            apk.write_bytes(b"edited" if is_edit else b"cold")
            mapping = folder / "mapping.txt"
            mapping.write_bytes(b"map")
            for api in ("28", "31"):
                path = folder / "profile" / api / apk.with_suffix(".dm").name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"profile")
            if phase == "edit" and change:
                {"mapping": mapping, "profile": path, "apk": apk, "lock": root / "tandoor.lock"}[change].write_bytes(b"bad")
            return json.dumps(dict(ok=True, signed=True, apk=str(apk), steps=[dict(step=":app shrink", seconds=10)]))

        def timed(root, env, command, phase):
            measured.append((command[0].name, phase))
            return fake(root, env, command, phase), dict(seconds=20, peak_kib=30), 40

        env = {k: "/fake" for k in ("JAVA_HOME", "ANDROID_HOME", "PATH", "TANDOOR_CMDLINE_TOOLS", "RUNNER_TEMP")}
        with patch.dict("os.environ", env, clear=True), patch.object(edits, "prepare_locked"), \
                patch.object(edits, "run", fake), patch.object(edits, "timed", timed), redirect_stdout(io.StringIO()):
            samples, hashes = edits.measure(work, 1)
        self.assertEqual(measured, [(tool, phase) for tool in edits.pairs(1) for phase in ("cold", "edit")])
        self.assertEqual(len(samples["edit"]), 6)
        self.assertNotEqual(hashes["cold"]["apk"], hashes["edit"]["apk"])

    def test_all_pairs(self):
        self.exercise()

    def test_drift_is_fatal(self):
        for output in ("mapping", "profile", "apk", "lock"):
            with self.subTest(output=output), self.assertRaises(ValueError):
                self.exercise(output)
