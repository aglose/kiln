"""Offline release and gh fixtures. Never execute the downloaded bytes."""

import hashlib
from http.client import IncompleteRead
from io import BytesIO
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError, URLError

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
            ("time.sleep", None),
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
        self.assertEqual(installer.install(COMMIT), 0)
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

    def test_a_pinned_digest_needs_no_release_lookup(self):
        self.downloads(DATA)
        self.assertEqual(installer.install(COMMIT, DIGEST), 0)
        installer.urlopen.assert_called_once()
        self.assertNotIn("api.github.com", installer.urlopen.call_args.args[0])
        installer.subprocess.run.assert_called_once()
        self.assertEqual(self.cli.read_bytes(), DATA)

    def test_a_missing_binary_for_a_pin_is_not_a_fallback(self):
        self.downloads(HTTPError("fixture", 404, "", {}, None))
        with self.assertRaises(HTTPError):
            installer.install(COMMIT, DIGEST)
        self.unchanged()

    def test_only_server_and_network_errors_are_tried_again(self):
        self.downloads(HTTPError("fixture", 502, "", {}, None), URLError("reset"), DATA)
        self.assertEqual(installer.install(COMMIT, DIGEST), 0)
        self.cli.write_bytes(b"previous")
        self.cli.chmod(0o644)
        self.downloads(*[URLError("reset")] * 3)
        with self.assertRaises(URLError):
            installer.install(COMMIT, DIGEST)
        self.downloads(HTTPError("fixture", 403, "", {}, None), DATA)
        with self.assertRaises(HTTPError):
            installer.install(COMMIT, DIGEST)
        self.unchanged()

    def test_a_broken_download_and_a_rate_limit_are_tried_again(self):
        class Broken(BytesIO):
            def read(self, *_):
                raise IncompleteRead(b"fix")
        self.downloads(HTTPError("fixture", 429, "", {}, None), Broken(), DATA)
        self.assertEqual(installer.install(COMMIT, DIGEST), 0)
        self.assertEqual(self.cli.read_bytes(), DATA)

    def test_one_failed_lookup_of_the_attestation_is_tried_again(self):
        self.downloads(DATA)
        installer.subprocess.run.side_effect = [subprocess.CalledProcessError(1, "gh"), None]
        self.assertEqual(installer.install(COMMIT, DIGEST), 0)
        self.assertEqual(self.cli.read_bytes(), DATA)

    def test_another_place_needs_a_digest_and_no_checkout(self):
        place = self.cli.parents[2] / "new/folder/tandoor"
        installer.subprocess.check_output.side_effect = AssertionError("looked at a checkout")
        with self.assertRaises(ValueError):
            installer.install(COMMIT, to=place)
        self.downloads(DATA)
        self.assertEqual(installer.install(COMMIT, DIGEST, place), 0)
        self.assertEqual((place.read_bytes(), place.stat().st_mode & 0o777), (DATA, 0o755))
        installer.subprocess.run.side_effect = subprocess.CalledProcessError(1, "gh")
        place.unlink()
        self.downloads(DATA)
        with self.assertRaises(subprocess.CalledProcessError):
            installer.install(COMMIT, DIGEST, place)
        self.assertEqual(list(place.parent.iterdir()), [])
        self.unchanged()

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
        for meta, checksum, data in [
            (META.replace(b"engine-", b"wrong-"), SUM, DATA),
            (META, SUM, DATA + b"x"), (META, SUM + SUM, DATA),
            (META, SUM.strip(), DATA),
        ]:
            self.downloads(meta, checksum, data)
            with self.assertRaises(ValueError):
                installer.install(COMMIT)
        self.downloads(DATA)
        with self.assertRaises(ValueError):
            installer.install(COMMIT, "0"*64)
        installer.subprocess.run.assert_not_called()
        self.unchanged()

    def test_matching_checksum_cannot_replace_provenance(self):
        self.downloads(META, SUM, DATA)
        installer.subprocess.run.side_effect = subprocess.CalledProcessError(3, "gh")
        with self.assertRaises(subprocess.CalledProcessError):
            installer.install(COMMIT)
        self.unchanged()
