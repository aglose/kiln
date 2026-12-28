"""Synthetic tests for the private Android gate. No project, JDK, SDK or network needed."""
import json
import os
from pathlib import Path
from subprocess import CompletedProcess, run
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import homesafe


class Readiness(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()

    def test_only_committed_files_and_explicit_services_are_copied(self):
        source = self.root / "source"
        source.mkdir()
        env = dict(PATH=os.environ["PATH"], HOME=str(self.root), GIT_CONFIG_NOSYSTEM="1")

        def git(*args):
            run(["git", *args], cwd=source, env=env, check=True, capture_output=True)

        git("init")
        (source / ".gitignore").write_text("local.credentials.properties\ngoogle-services.json\n")
        (source / "androidApp").mkdir()
        script = source / "androidApp/build.gradle.kts"
        script.write_text("tracked")
        git("add", ".")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "initial")
        script.write_text("dirty")
        (source / "local.credentials.properties").write_text("private")
        services = source / "androidApp/google-services.json"
        services.write_text("{}")
        dest = self.root / "clone"
        homesafe.checkout(source, dest, env, None)
        self.assertFalse((dest / "local.credentials.properties").exists())
        self.assertFalse((dest / "androidApp/google-services.json").exists())
        self.assertEqual((dest / "androidApp/build.gradle.kts").read_text(), "tracked")
        homesafe.checkout(source, self.root / "configured", env, services)
        self.assertEqual((self.root / "configured/androidApp/google-services.json").read_text(), "{}")
        self.assertEqual(script.read_text(), "dirty")

    def test_refusal_redacts_private_values_and_skips_build(self):
        result = CompletedProcess([], 1, json.dumps({
            "ok": False, "errors": [{"message": "private/project: devCompileOnly, secret"}]
        }), "private")
        with patch.object(homesafe, "checkout"), patch.object(homesafe.subprocess, "run", return_value=result) as run, \
                patch.dict(os.environ, KILN_REMOTE_CACHE_URL="private", ANDROID_KEYSTORE_PASSWORD="secret"):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.gate(self.root, self.root, "release", None, True)
            self.assertIn("hot-reload", str(error.exception))
            self.assertNotIn("private", str(error.exception))
            self.assertNotIn("secret", str(error.exception))
            self.assertEqual(run.call_count, 1)
            self.assertEqual(run.call_args.args[0], ["kiln", "import", "--variant", "release", "--json"])
            env = run.call_args.kwargs["env"]
            self.assertNotIn("KILN_REMOTE_CACHE_URL", env)
            self.assertNotIn("ANDROID_KEYSTORE_PASSWORD", env)
            self.assertEqual(env["KILN_STRICT_IMPORT"], "1")

    def test_even_success_must_have_complete_matching_comparison(self):
        valid = dict(ok=True, variant="debug", gaps=[], order=[])
        for change in [dict(order=["changed"]), dict(gaps=["unsupported"]), dict(variant="release"), dict(gaps=None)]:
            result = CompletedProcess([], 0, json.dumps({**valid, **change}))
            with patch.object(homesafe.subprocess, "run", return_value=result), self.assertRaises(homesafe.Blocked):
                homesafe.kiln(self.root, {}, "check", "debug")

    def test_gate_uses_distinct_trees_and_checks_lock_before_parity(self):
        commands = []

        def fake(args, cwd, **options):
            commands.append((args, cwd))
            if args[0] == "git":
                Path(args[-1]).mkdir()
            if args[0] == "./gradlew":
                folder = cwd / "androidApp/build/outputs/apk/debug"
                folder.mkdir(parents=True)
                (folder / "reference.apk").touch()
            if args[:2] == ["kiln", "build"]:
                (cwd / "debug.apk").touch()
            return CompletedProcess(args, 0, json.dumps(dict(ok=True, variant="debug", gaps=[], order=[],
                                                            signed=True, apk="debug.apk")))

        with patch.object(homesafe.subprocess, "run", side_effect=fake), patch.object(homesafe, "compare") as compare:
            homesafe.gate(self.root, self.root, "debug", None, False)
            self.assertEqual([args[1] for args, _ in commands], ["clone", "import", "check", "--no-scan", "build"])
            self.assertIn("--offline", commands[2][0])
            self.assertIn("--locked", commands[-1][0])
            self.assertNotEqual(commands[-1][1], commands[-2][1])
            compare.assert_called_once()

    def test_apk_comparison_checks_signer_classes_and_payload(self):
        a, b = self.root / "a.apk", self.root / "b.apk"
        env = {"ANDROID_HOME": "/sdk"}

        def apk(path, payload=b"ok"):
            with ZipFile(path, "w") as archive:
                archive.writestr("assets/image", payload)
                archive.writestr("classes.dex", b"dex\n039\0")

        def sdk(root, env, args, stage):
            if stage == "apksigner":
                return b"Signer #1 certificate SHA-256 digest: " + signatures[args[-1]]
            if stage == "aapt2":
                return {"badging": b"package: name='sample.debug'", "xmltree": b"E: manifest",
                        "resources": b"resource 0x1"}[args[2]]
            return b""

        signatures = {a: b"a"*64, b: b"a"*64}
        apk(a)
        apk(b)
        with patch.object(homesafe, "run", side_effect=sdk), \
                patch.object(homesafe, "dex_classes", return_value=(1, {b"Lsample/MainActivity;"})) as dex:
            homesafe.compare(a, b, env)
            self.assertEqual(dex.call_args.kwargs["required"], b"Lsample/MainActivity;")
            signatures[b] = b"b"*64
            with self.assertRaisesRegex(homesafe.Blocked, "signer"):
                homesafe.compare(a, b, env)
            signatures[b] = signatures[a]
            apk(b, b"changed")
            with self.assertRaisesRegex(homesafe.Blocked, "payload"):
                homesafe.compare(a, b, env)
            dex.side_effect = [(1, {b"A"}), (1, {b"B"})]
            with self.assertRaisesRegex(homesafe.Blocked, "DEX"):
                homesafe.compare(a, b, env)


if __name__ == "__main__":
    unittest.main()
