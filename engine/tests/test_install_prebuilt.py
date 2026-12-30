"""Offline release and gh fixtures. Never execute the downloaded bytes."""

import hashlib
from io import BytesIO
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import install_prebuilt as installer

COMMIT = "a" * 40
DATA = b"fixture"
DIGEST = hashlib.sha256(DATA).hexdigest()
SUM = f"{DIGEST}  tandoor-linux-x64\n".encode()
TAG = "engine-" + COMMIT
META = json.dumps(dict(tag_name=TAG, draft=False, prerelease=True)).encode()


class Installation(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.cli = root / "target/release/tandoor"
        self.cli.parent.mkdir(parents=True)
        self.cli.write_bytes(b"previous")
        engine = patch.object(installer, "ENGINE", root)
        engine.start()
        self.addCleanup(engine.stop)
        for target, value in [
            ("platform.system", "Linux"), ("platform.machine", "x86_64"),
            ("subprocess.check_output", COMMIT + "\n"), ("subprocess.run", None), ("urlopen", None),
        ]:
            p = patch("install_prebuilt." + target, return_value=value)
            p.start()
            self.addCleanup(p.stop)

    def downloads(self, *items):
        installer.urlopen.side_effect = [BytesIO(i) if isinstance(i, bytes) else i for i in items]

    def unchanged(self):
        self.assertEqual(list(self.cli.parent.iterdir()), [self.cli])
        self.assertEqual(self.cli.read_bytes(), b"previous")

    def test_install(self):
        self.downloads(META, SUM, DATA)
        self.assertEqual(installer.install(COMMIT, DIGEST), 0)
        base = f"https://github.com/aglose/tandoor/releases/download/{TAG}/tandoor-linux-x64"
        self.assertEqual([c.args[0] for c in installer.urlopen.call_args_list], [
            f"https://api.github.com/repos/aglose/tandoor/releases/tags/{TAG}", base + ".sha256", base])
        args = installer.subprocess.run.call_args.args[0]
        installer.subprocess.run.assert_called_once_with([
            "gh", "attestation", "verify", args[3], "--repo", "aglose/tandoor",
            "--signer-workflow", "aglose/tandoor/.github/workflows/engine-prebuilt.yml",
            "--source-ref", "refs/heads/main", "--source-digest", COMMIT, "--deny-self-hosted-runners"
        ], check=True)
        self.assertEqual(Path(args[3]).name, "tandoor-linux-x64")
        self.assertEqual(self.cli.read_bytes(), DATA)
        self.assertEqual(self.cli.stat().st_mode & 0o777, 0o755)

    def test_only_missing_release_allows_fallback(self):
        missing = HTTPError("fixture", 404, "", {}, None)
        self.downloads(missing)
        self.assertEqual(installer.install(COMMIT), 3)
        for responses in [(META, missing), (META, SUM, missing), (HTTPError("fixture", 403, "", {}, None),)]:
            self.downloads(*responses)
            with self.assertRaises(HTTPError):
                installer.install(COMMIT)
        self.unchanged()

    def test_bad_pins_and_platform(self):
        for ref, digest in [("main", None), ("b"*40, None), (COMMIT, "broken")]:
            with self.assertRaises(ValueError):
                installer.install(ref, digest)
        installer.platform.machine.return_value = "aarch64"
        with self.assertRaises(ValueError):
            installer.install(COMMIT)
        installer.urlopen.assert_not_called()
        self.unchanged()

    def test_wrong_release_or_checksum(self):
        for meta, checksum, data, pin in [
            (META.replace(b"engine-", b"wrong-"), SUM, DATA, None),
            (META, SUM, DATA + b"x", None), (META, SUM + SUM, DATA, None),
            (META, SUM, DATA, "0"*64), (META, SUM.strip(), DATA, None),
        ]:
            self.downloads(meta, checksum, data)
            with self.assertRaises(ValueError):
                installer.install(COMMIT, pin)
        installer.subprocess.run.assert_not_called()
        self.unchanged()

    def test_matching_checksum_cannot_replace_provenance(self):
        self.downloads(META, SUM, DATA)
        installer.subprocess.run.side_effect = subprocess.CalledProcessError(3, "gh")
        with self.assertRaises(subprocess.CalledProcessError):
            installer.install(COMMIT)
        self.unchanged()
