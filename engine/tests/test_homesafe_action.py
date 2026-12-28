"""Exercise the composite action's shell without a network or a private checkout."""
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import textwrap
import unittest


class PrivateAction(unittest.TestCase):
    def test_dispatch_and_mode_guards(self):
        script = (Path(__file__).resolve().parents[2] / "homesafe/action.yml").read_text()
        shell = textwrap.dedent(script.split("      run: |\n", 1)[1])
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "homesafe").mkdir()
            (root / "engine").mkdir()
            for name in ("python3", "cargo"):
                exe = root / name
                exe.write_text('#!/bin/bash\nprintf "%s|" "$@"\necho\n')
                exe.chmod(0o755)

            def run(**change):
                env = dict(PATH=f"{root}:{os.environ['PATH']}", ACTION_DIR=str(root / "homesafe"),
                           PRIVATE="true", EVENT_NAME="workflow_dispatch", RUNNER_OS="Linux",
                           GITHUB_WORKSPACE="private tree", MODE="debug")
                return subprocess.run(["bash", "-c", shell], env={**env, **change}, capture_output=True, text=True)

            for change in [dict(PRIVATE="false"), dict(EVENT_NAME="pull_request"),
                           dict(RUNNER_OS="macOS"), dict(MODE="unexpected")]:
                result = run(**change)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("install_sdk", result.stdout)
            device = run(MODE="device")
            self.assertEqual(device.returncode, 0, device.stderr)
            self.assertEqual(device.stdout.splitlines()[-1],
                             "-B|tests/homesafe_device.py|private tree|--apksim-image|ghcr.io/aglose/apksim:0.95.0|--verify-app-apk|")
            for mode, flags in [("debug", ""), ("debug-lint", "--lint|"),
                                ("release-import", "--variant|release|--import-only|")]:
                result = run(MODE=mode)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines()[-1], "-B|tests/homesafe.py|private tree|" + flags)
