"""Synthetic checks for the hosted cold release comparison."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import homesafe_cold as cold


class CleanOptimized(unittest.TestCase):
    def test_only_hosted(self):
        with patch.dict("os.environ", {}, clear=True), patch.object(cold, "measure") as measure:
            with self.assertRaises(ValueError):
                cold.main("release", 0)
            measure.assert_not_called()

    def exercise(self, variant, change=None):
        bundle = variant == "release"
        calls = []
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        work = Path(temp.name).resolve()

        def fake(root, env, cmd, phase):
            if phase == "revision":
                return cold.REVISION.encode()
            if phase in ("archive", "throwaway key"):
                return
            if phase == "unpack":
                self.assertFalse(list(root.iterdir()))
                (root / "tandoor.lock").write_bytes(b"lock")
                (root / "androidApp/src/main/kotlin").mkdir(parents=True)
                return
            self.assertEqual("--offline" in cmd, phase != "prepare" or cmd[0].name == "harness")
            self.assertEqual("--bundle" in cmd, bundle)
            self.assertEqual((root / "androidApp/google-services.json").exists(), bundle)
            self.assertEqual("ANDROID_KEYSTORE_FILE" in env, bundle)
            self.assertEqual((env["TANDOOR_CACHE"], env["TANDOOR_THREADS"], env["TANDOOR_HEAP"]), ("off", "4", "6g"))
            at = root / ".tandoor" / variant / "androidApp"
            at.mkdir(parents=True, exist_ok=phase == "edit")
            path = at / f"androidApp-{variant}.{'aab' if bundle else 'apk'}"
            path.write_bytes(b"edited" if phase == "edit" else b"product")
            (at / "mapping.txt").write_bytes(b"mapping")
            if not bundle:
                for api in ("28", "31"):
                    dm = at / "profile" / api / path.with_suffix(".dm").name
                    dm.parent.mkdir(parents=True, exist_ok=True)
                    dm.write_bytes(b"profile")
            if change and phase == "harness":
                {"product": path, "mapping": at / "mapping.txt", "lock": root / "tandoor.lock"}[change].write_bytes(b"bad")
            return json.dumps({"ok": True, "signed": True, "bundle" if bundle else "apk": str(path),
                               "steps": [{"step": ":app shrink", "start": 10, "seconds": 20},
                                         {"step": ":app apk", "start": 30, "seconds": 2}]})

        def timed(root, env, cmd, phase):
            calls.append(cmd[0].name)
            return fake(root, env, cmd, phase), dict(seconds=32.1, peak_kib=123), 456

        env = {k: "/fake" for k in ("JAVA_HOME", "ANDROID_HOME", "PATH", "TANDOOR_CMDLINE_TOOLS", "RUNNER_TEMP")}
        with patch.dict("os.environ", env, clear=True), patch.object(cold, "prepare_locked"), \
                patch.object(cold, "run", fake), patch.object(cold, "timed", timed), redirect_stdout(io.StringIO()):
            samples, _, _ = cold.measure(work, variant, 1)
        self.assertEqual(calls, cold.pairs(1))
        self.assertEqual([row["pair"] for row in samples], [1, 1, 2, 2, 3, 3])
        self.assertEqual(samples[0]["steps"], dict(before=10, shrink=20, after=2))

    def test_pairs_and_parity(self):
        for variant in (cold.VARIANT, "release"):
            self.exercise(variant)
            for output in ("product", "mapping", "lock"):
                with self.subTest(variant=variant, output=output), self.assertRaises(ValueError):
                    self.exercise(variant, output)

    def test_no_shrink(self):
        with self.assertRaises(ValueError):
            cold.phases({"steps": []})
