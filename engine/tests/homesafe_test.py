"""Synthetic tests for the private Android gate. No project, JDK, SDK or network needed."""
import json
import os
from pathlib import Path
from subprocess import CompletedProcess, run
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile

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
        with self.assertRaisesRegex(homesafe.Blocked, "missing services file"):
            homesafe.checkout(source, self.root / "missing-svc", env, self.root / "absent.json")
        with self.assertRaisesRegex(homesafe.Blocked, "source checkout not found"):
            homesafe.checkout(self.root / "no-such-repo", self.root / "bad-src", env, None)

        # Committed nested kiln.xdl fails fresh-checkout validation.
        (source / "androidApp/kiln.xdl").write_text("androidApplication {}")
        git("add", "androidApp/kiln.xdl")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "kiln")
        with self.assertRaisesRegex(homesafe.Blocked, "fresh Gradle checkout"):
            homesafe.checkout(source, self.root / "not-fresh", env, None)

    def test_refusal_redacts_private_values_and_skips_build(self):
        result = CompletedProcess([], 1, json.dumps({
            "ok": False, "errors": [
                {"message": "Android-only import differs from Gradle:"},
                {"message": "- private/project: devCompileOnly, secret"},
            ]
        }), "private")
        with patch.object(homesafe.subprocess, "run", return_value=result) as mocked, \
                patch.object(homesafe, "checkout"), \
                patch.dict(os.environ, JAVA_HOME="/jdk", KILN_REMOTE_CACHE_URL="private",
                           ANDROID_KEYSTORE_PASSWORD="secret"):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.gate(self.root, self.root, "release", None, True)
            self.assertIn("errors={'hot-reload': 1}", str(error.exception))
            self.assertNotIn("private", str(error.exception))
            self.assertNotIn("secret", str(error.exception))
            self.assertEqual(mocked.call_count, 1)
            self.assertEqual(mocked.call_args.args[0],
                             ["kiln", "import", "--android-only", "--variant", "release", "--json"])
            env = mocked.call_args.kwargs["env"]
            self.assertNotIn("KILN_REMOTE_CACHE_URL", env)
            self.assertNotIn("ANDROID_KEYSTORE_PASSWORD", env)
            self.assertEqual(env["KILN_STRICT_IMPORT"], "1")
            self.assertEqual(env["ANDROID_USER_HOME"], str(self.root / "android-home"))
            self.assertTrue(env["PATH"].startswith("/jdk/bin" + os.pathsep))

    def test_build_failure_and_cli_errors_are_classified_and_redacted(self):
        build_fail = CompletedProcess([], 1, json.dumps({
            "ok": False,
            "failed": [
                {"step": ":privateFeature kotlin", "errors": [{"message": "private/Secret.kt: KSP processor failed"}]},
                {"step": ":androidApp d8", "errors": [{"message": "private/Bad.class: dex error"}]},
            ],
        }))
        with patch.object(homesafe.subprocess, "run", return_value=build_fail):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.kiln(self.root, {}, "build", "debug", ":androidApp", "--once", "--locked")
            text = str(error.exception)
            self.assertIn("failed={'kotlin': 1, 'dex': 1}", text)
            self.assertIn("'processor': 1", text)
            self.assertNotIn("private", text)
            self.assertNotIn("Secret", text)

        unknown_opt = CompletedProcess([], 1, json.dumps({
            "ok": False, "errors": [{"message": "unknown option --android-only\nkiln build ..."}]
        }))
        with patch.object(homesafe.subprocess, "run", return_value=unknown_opt):
            with self.assertRaisesRegex(homesafe.Blocked, "'cli': 1"):
                homesafe.kiln(self.root, {}, "import", "debug", "--android-only")

        scope_err = CompletedProcess([], 1, json.dumps({
            "ok": False, "errors": [{"message": ":private depends on :desktop, which is outside the Android import"}]
        }))
        with patch.object(homesafe.subprocess, "run", return_value=scope_err):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.kiln(self.root, {}, "import", "debug", "--android-only")
            self.assertIn("'android-scope': 1", str(error.exception))
            self.assertNotIn("private", str(error.exception))
            self.assertNotIn("desktop", str(error.exception))

        invalid_json = CompletedProcess([], 137, b"")
        with patch.object(homesafe.subprocess, "run", return_value=invalid_json):
            with self.assertRaisesRegex(homesafe.Blocked, r"no valid JSON report \(exit=137\)"):
                homesafe.kiln(self.root, {}, "import", "debug", "--android-only")

        with patch.object(homesafe.subprocess, "run", side_effect=FileNotFoundError):
            with self.assertRaisesRegex(homesafe.Blocked, "executable not found"):
                homesafe.kiln(self.root, {}, "import", "debug", "--android-only")

    def test_even_success_must_have_complete_matching_comparison(self):
        valid = dict(ok=True, variant="debug", gaps=[], order=[])
        for change in [
            dict(order=["changed"]),
            dict(gaps=["unsupported"]),
            dict(variant="release"),
            dict(gaps=None),
            dict(ok=False, gaps=None, order=None),
        ]:
            result = CompletedProcess([], 0, json.dumps({**valid, **change}))
            with patch.object(homesafe.subprocess, "run", return_value=result), self.assertRaises(homesafe.Blocked):
                homesafe.kiln(self.root, {}, "check", "debug", "--android-only")

    def test_gate_uses_distinct_trees_and_checks_lock_before_parity(self):
        commands = []
        envs = []

        def fake(args, cwd, **options):
            commands.append((args, cwd))
            envs.append(options.get("env", {}))
            if args[0] == "git":
                Path(args[-1]).mkdir()
            if args[:2] == ["kiln", "import"]:
                (cwd / "kiln.xdl").write_text("project {}\n")
                (cwd / "kiln.lock").write_text("[import]\ndebug\nstamp\n\n[import scope]\nandroid\n")
                (cwd / ".kiln").mkdir(exist_ok=True)
                (cwd / ".kiln/gradle.json").write_text("{}")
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
            self.assertEqual([args[1] for args, _ in commands], ["clone", "import", "check", "--no-daemon", "build"])
            self.assertIn("--android-only", commands[1][0])
            self.assertIn("--android-only", commands[2][0])
            self.assertIn("--offline", commands[2][0])
            self.assertIn("--no-scan", commands[3][0])
            self.assertIn("--locked", commands[4][0])
            self.assertNotIn("--android-only", commands[4][0])
            self.assertNotEqual(commands[4][1], commands[3][1])
            self.assertEqual(envs[3]["ANDROID_USER_HOME"], envs[4]["ANDROID_USER_HOME"])
            self.assertTrue((self.root / "android-home").is_dir())
            compare.assert_called_once()

    def test_gate_rejects_missing_import_artifacts_and_mutated_lock(self):
        def make_fake(*, pending=False, scoped=True, mutate_in=None):
            def fake(args, cwd, **options):
                if args[0] == "git":
                    Path(args[-1]).mkdir()
                if args[:2] == ["kiln", "import"]:
                    (cwd / "kiln.xdl").write_text("project {}\n")
                    (cwd / "kiln.lock").write_text("[import scope]\nandroid\n" if scoped else "v1\n")
                    (cwd / ".kiln").mkdir(exist_ok=True)
                    (cwd / ".kiln/gradle.json").write_text("{}")
                    if pending:
                        (cwd / ".kiln/import-pending").write_text("pending")
                if mutate_in and args[:2] == ["kiln", mutate_in]:
                    (cwd / "kiln.lock").write_text("v2\n")
                if args[0] == "./gradlew":
                    folder = cwd / "androidApp/build/outputs/apk/debug"
                    folder.mkdir(parents=True)
                    (folder / "reference.apk").touch()
                if args[:2] == ["kiln", "build"]:
                    (cwd / "debug.apk").touch()
                return CompletedProcess(args, 0, json.dumps(dict(ok=True, variant="debug", gaps=[], order=[],
                                                                signed=True, apk="debug.apk")))
            return fake

        with patch.object(homesafe.subprocess, "run", side_effect=make_fake(pending=True)):
            with self.assertRaisesRegex(homesafe.Blocked, "pending import"):
                homesafe.gate(self.root, self.root / "w1", "debug", None, True)

        with patch.object(homesafe.subprocess, "run", side_effect=make_fake(scoped=False)):
            with self.assertRaisesRegex(homesafe.Blocked, "android-only scope"):
                homesafe.gate(self.root, self.root / "w0", "debug", None, True)

        with patch.object(homesafe.subprocess, "run", side_effect=make_fake(mutate_in="check")):
            with self.assertRaisesRegex(homesafe.Blocked, "check: kiln.lock changed"):
                homesafe.gate(self.root, self.root / "w2", "debug", None, True)

        with patch.object(homesafe.subprocess, "run", side_effect=make_fake(mutate_in="build")), \
                patch.object(homesafe, "compare"):
            with self.assertRaisesRegex(homesafe.Blocked, "build: kiln.lock changed"):
                homesafe.gate(self.root, self.root / "w3", "debug", None, False)

    def test_apk_comparison_checks_signer_classes_and_payload(self):
        a, b = self.root / "a.apk", self.root / "b.apk"
        env = {"ANDROID_HOME": "/sdk"}

        def apk(path, payload=b"ok", extra=(), dex_ver=b"039", compress=ZIP_DEFLATED):
            with ZipFile(path, "w", compression=compress) as archive:
                archive.writestr("assets/image", payload)
                archive.writestr("classes.dex", b"dex\n" + dex_ver + b"\0")
                for name, data in extra:
                    archive.writestr(name, data)

        badging = {
            a: b"package: name='sample.debug'\nlaunchable-activity: name='sample.ui.StartActivity'",
            b: b"package: name='sample.debug'\nlaunchable-activity: name='sample.ui.StartActivity'",
        }
        resources = {
            a: b"resource 0x1\n      (default) (attr) flags\n        b=0x2\n        a=0x1\n",
            b: b"resource 0x1\n      (default) (attr) flags\n        a=0x1\n        b=0x2\n",
        }
        xmltrees = {
            (a, "AndroidManifest.xml"): b"E: manifest (line=1)",
            (b, "AndroidManifest.xml"): b"E: manifest (line=2)",
            (a, "res/layout/main.xml"): b"E: LinearLayout (line=1)",
            (b, "res/layout/main.xml"): b"E: LinearLayout (line=9)",
        }

        def sdk(root, env, args, stage):
            if stage == "apksigner":
                return b"Signer #1 certificate SHA-256 digest: " + signatures[args[-1]]
            if stage == "aapt2":
                kind = args[2]
                if kind == "badging":
                    return badging[args[3]]
                if kind == "resources":
                    return resources[args[3]]
                if kind == "xmltree":
                    return xmltrees[(args[3], args[5])]
            return b""

        signatures = {a: b"a" * 64, b: b"a" * 64}
        apk(a, extra=[("res/layout/main.xml", b"\x03\x00\x08\x00LEFT")])
        apk(b, extra=[("res/layout/main.xml", b"\x03\x00\x08\x00RIGHT")])
        base_classes = {b"Lsample/ui/StartActivity;"}
        with patch.object(homesafe, "run", side_effect=sdk), \
                patch.object(homesafe, "dex_classes") as dex:
            # Tolerates D8 external synthetic helpers, reordered (attr) symbols, and matching decoded binary XML.
            def generated(archive, *, synthetic, **kwargs):
                helper = b"Llib/Foo$$ExternalSyntheticBackport0;" if archive.filename == str(a) else b"Llib/Bar$$ExternalSyntheticAutoCloseableDispatcher1;"
                synthetic.add(helper)
                return 1, base_classes | {helper}

            dex.side_effect = generated
            homesafe.compare(a, b, env)
            self.assertEqual(dex.call_args.kwargs["required"], b"Lsample/ui/StartActivity;")
            # A name alone is not evidence that a class was synthesized.
            dex.side_effect = [(1, base_classes | {b"Llib/Foo$$ExternalSyntheticBackport0;"}), (1, base_classes)]
            with self.assertRaisesRegex(homesafe.Blocked, "DEX classes differ"):
                homesafe.compare(a, b, env)

            dex.side_effect = None
            dex.return_value = (1, base_classes)

            signatures[b] = b"b" * 64
            with self.assertRaisesRegex(homesafe.Blocked, "APK signer differs"):
                homesafe.compare(a, b, env)
            signatures[b] = signatures[a]

            apk(b, b"changed", extra=[("res/layout/main.xml", b"\x03\x00\x08\x00RIGHT")])
            with self.assertRaisesRegex(homesafe.Blocked, r"payload.*'assets': 1"):
                homesafe.compare(a, b, env)

            apk(b, b"ok", extra=[("res/layout/main.xml", b"\x03\x00\x08\x00RIGHT")], compress=ZIP_STORED)
            with self.assertRaisesRegex(homesafe.Blocked, "compression"):
                homesafe.compare(a, b, env)

            apk(b, b"ok", extra=[("res/layout/main.xml", b"\x03\x00\x08\x00RIGHT"), ("lib/arm64-v8a/libx.so", b"1")])
            with self.assertRaisesRegex(homesafe.Blocked, r"inventory.*'lib': 1"):
                homesafe.compare(a, b, env)

            apk(b, b"ok", extra=[("res/layout/main.xml", b"\x03\x00\x08\x00RIGHT")], dex_ver=b"040")
            with self.assertRaisesRegex(homesafe.Blocked, "DEX version differs"):
                homesafe.compare(a, b, env)

            apk(b, b"ok", extra=[("res/layout/main.xml", b"\x03\x00\x08\x00RIGHT")])
            dex.side_effect = [(1, base_classes | {b"LA;"}), (1, base_classes | {b"LB;"})]
            with self.assertRaisesRegex(homesafe.Blocked, r"DEX classes differ \(only_gradle=1 only_kiln=1\)"):
                homesafe.compare(a, b, env)

            dex.side_effect = ValueError("Missing DEX class b'Lprivate/MainActivity;'")
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.compare(a, b, env)
            self.assertEqual(str(error.exception), "missing launcher activity in DEX")
            self.assertNotIn("private", str(error.exception))

            # Falls back to <base>.MainActivity when badging omits launchable-activity.
            badging[a] = b"package: name='sample.debug'"
            badging[b] = b"package: name='sample.debug'"
            dex.side_effect = None
            dex.return_value = (1, {b"Lsample/MainActivity;"})
            homesafe.compare(a, b, env)
            self.assertEqual(dex.call_args.kwargs["required"], b"Lsample/MainActivity;")

        with self.assertRaisesRegex(homesafe.Blocked, "ANDROID_HOME"):
            homesafe.compare(a, b, {})


if __name__ == "__main__":
    unittest.main()
