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
            project = root / "private tree"
            subprocess.run(["git", "init", "-q", str(project)], check=True)
            subprocess.run(["git", "-C", str(project), "-c", "user.name=Test", "-c", "user.email=test@example.com",
                            "-c", "commit.gpgsign=false", "commit", "-qm", "fixture", "--allow-empty"], check=True)
            sha = subprocess.check_output(["git", "-C", str(project), "rev-parse", "HEAD"], text=True).strip()
            for name in ("python3", "cargo"):
                exe = root / name
                exe.write_text("""#!/bin/bash
if [[ "$1" == "-B" ]]; then
  [[ -d "$HOME" && -d "$TMPDIR" && "$HOME" == "$RUNNER_TEMP"/tandoor-private.*/home &&
     "$TMPDIR" == "${HOME%/home}/tmp" && -z "${SERVICES_FILE+x}" ]] || exit 44
  [[ "${FAIL_DRIVER:-}" != yes ]] || exit 45
fi
printf "%s|" "$@"
echo
""")
                exe.chmod(0o755)

            def run(**change):
                env = dict(PATH=f"{root}:{os.environ['PATH']}", ACTION_DIR=str(root / "homesafe"),
                           PRIVATE="true", EVENT_NAME="workflow_dispatch", RUNNER_OS="Linux",
                           GITHUB_WORKSPACE=str(project), MODE="debug", RUNNER_TEMP=str(root),
                           GITHUB_SHA=sha, SERVICES_FILE="")
                return subprocess.run(["bash", "-c", shell], env={**env, **change}, capture_output=True, text=True)

            for change in [dict(PRIVATE="false"), dict(EVENT_NAME="pull_request"),
                           dict(RUNNER_OS="macOS"), dict(MODE="unexpected"), dict(GITHUB_SHA="0" * 40),
                           dict(SERVICES_FILE="private-value"), dict(SERVICES_FILE=str(root / "private-value"))]:
                result = run(**change)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("install_sdk", result.stdout)
                self.assertNotIn("private-value", result.stdout + result.stderr)
            device = run(MODE="device")
            self.assertEqual(device.returncode, 0, device.stderr)
            self.assertEqual(device.stdout.splitlines()[-1],
                             f"-B|tests/homesafe_device.py|{project}|--apksim-image|ghcr.io/aglose/apksim:0.104.0|--verify-app-apk|")
            release_diag = run(MODE="release-diagnose")
            self.assertEqual(release_diag.returncode, 0, release_diag.stderr)
            self.assertEqual(release_diag.stdout.splitlines()[-1],
                             f"-B|tests/homesafe_release.py|diagnose-source|{project}|--json|")
            for mode, flags in [("debug", ""), ("debug-lint", "--lint|"),
                                ("release-import", "--variant|release|--import-only|")]:
                result = run(MODE=mode)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines()[-1], f"-B|tests/homesafe.py|{project}|" + flags)
            services = root / "private services.json"
            services.write_text("private-value")
            for mode in ("debug", "debug-lint", "device", "release-import", "release-diagnose"):
                result = run(MODE=mode, SERVICES_FILE=str(services))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(result.stdout.splitlines()[-1].endswith(f"|--services|{services}|"))
                self.assertNotIn("private-value", result.stdout + result.stderr)
            self.assertEqual(list(root.glob("tandoor-private.*")), [])
            self.assertEqual(run(FAIL_DRIVER="yes").returncode, 45)
            self.assertEqual(list(root.glob("tandoor-private.*")), [])
