"""Offline orchestration checks. No Android SDK, JDK or private inputs required."""
from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

from homesafe import Blocked
import homesafe_splits as splits


def option(command, name):
    return next(arg.split("=", 1)[1] for arg in command if arg.startswith(name + "="))


class SplitProbeTest(unittest.TestCase):
    def setUp(self):
        files = tempfile.TemporaryDirectory()
        self.addCleanup(files.cleanup)
        root = Path(files.name)
        self.jar = root / "private.jar"
        self.jar.write_bytes(b"test tool")
        self.bundles = (root / "private-ref.aab", root / "private-cand.aab")
        for bundle in self.bundles:
            bundle.touch()
        self.options = dict(bundletool=self.jar, expected_package="private.app", expected_version_code=42,
                            expected_abis={"arm64-v8a", "x86_64"},
                            env={"JAVA_HOME": "/jdk", "ANDROID_SDK_ROOT": "/sdk", "HOME": "/private-override",
                                 "PATH": "/private-override", "TMPDIR": str(root), "JAVA_TOOL_OPTIONS": "private-override",
                                 "JDK_JAVA_OPTIONS": "private-override", "_JAVA_OPTIONS": "private-override",
                                 "ANDROID_USER_HOME": "/private-override", "TANDOOR_SIGNING_PASSWORD": "private-override"})
        self.calls = []
        for target, value in (
            ("BUNDLETOOL_SHA256", hashlib.sha256(self.jar.read_bytes()).hexdigest()),
            ("compare_archives", Mock(side_effect=[3, 4])),
        ):
            replacement = patch.object(splits, target, value)
            replacement.start()
            self.addCleanup(replacement.stop)
        runner = patch.object(subprocess, "run", side_effect=self.fake_run)
        self.run_tool = runner.start()
        self.addCleanup(runner.stop)

    def fake_run(self, command, *, cwd, env, timeout, stdin, stdout, stderr):
        self.assertEqual((stdin, stdout, stderr), (subprocess.DEVNULL,) * 3)
        self.assertTrue(0 < timeout <= 300)
        self.assertNotIn("private-override", repr(env))
        self.assertEqual(env["ANDROID_HOME"], "/sdk")
        self.assertEqual(cwd.parent, self.jar.parent)
        self.assertEqual(Path(env["HOME"]).parent, cwd)
        self.assertEqual(Path(env["TMPDIR"]), cwd)
        self.assertEqual(cwd.stat().st_mode & 0o077, 0)
        self.assertIn(f"-Duser.home={env['HOME']}", " ".join(command))
        if command[0] == "/jdk/bin/keytool":
            self.key = Path(command[command.index("-keystore") + 1])
            self.assertEqual(self.key.parent, cwd)
            self.key.touch()
        else:
            self.assertEqual(command[0], "/jdk/bin/java")
            self.assertIn("build-apks", command)
            jar = Path(command[command.index("-jar") + 1])
            self.assertEqual(jar.parent, cwd)
            self.assertEqual(jar.read_bytes(), b"test tool")
            self.assertEqual(option(command, "--ks"), str(self.key))
            spec = json.loads(Path(option(command, "--device-spec")).read_text())
            output = Path(option(command, "--output"))
            self.calls.append((Path(option(command, "--bundle")), spec, output))
            with output.open("xb") as archive:
                archive.write(b"test archive")
        return subprocess.CompletedProcess(command, 0)

    def probe(self, **overrides):
        return splits.compare_splits(*self.bundles, **(self.options | overrides))

    def test_device_pairs_and_isolation(self):
        self.assertEqual(self.probe(), {"devices": 2, "apks": 7})
        self.assertEqual(self.run_tool.call_count, 5)
        devices = (("arm64-v8a", 36, ["en"]), ("x86_64", 34, ["en", "es"]))
        for i, (abi, sdk, locales) in enumerate(devices):
            pair = self.calls[2 * i:2 * i + 2]
            self.assertEqual(tuple(item[0] for item in pair), self.bundles)
            for _, spec, _ in pair:
                self.assertEqual(spec, dict(supportedAbis=[abi], sdkVersion=sdk,
                                            screenDensity=480, supportedLocales=locales))
            comparison = splits.compare_archives.call_args_list[i]
            self.assertEqual(comparison.args, tuple(item[2] for item in pair))
            self.assertEqual(comparison.kwargs, dict(abi=abi, expected_package="private.app",
                             expected_version_code=42, env=self.run_tool.call_args.kwargs["env"], required_locales=()))
        self.assertFalse(self.key.parent.exists())

    def test_production_requires_localized_text_for_each_requested_language(self):
        self.probe(expected_package="com.meticulouscreations.homesafe")
        self.assertEqual([call.kwargs["required_locales"] for call in splits.compare_archives.call_args_list],
                         [("en",), ("en", "es")])

    def test_other_packages_do_not_require_language_splits(self):
        self.probe(expected_package="com.meticulouscreations.homesafe.preview")
        self.assertEqual([call.kwargs["required_locales"] for call in splits.compare_archives.call_args_list],
                         [(), ()])

    def test_empty_abis_only_relaxes_native_check(self):
        self.probe(expected_abis=frozenset())
        self.assertEqual([call.kwargs["abi"] for call in splits.compare_archives.call_args_list], [None, None])
        self.assertEqual([spec["supportedAbis"] for _, spec, _ in self.calls],
                         [["arm64-v8a"], ["arm64-v8a"], ["x86_64"], ["x86_64"]])

    def test_unspecified_abis_do_not_relax_native_check(self):
        self.probe(expected_abis=None)
        self.assertEqual([call.kwargs["abi"] for call in splits.compare_archives.call_args_list],
                         ["arm64-v8a", "x86_64"])

    def test_invalid_inputs_do_not_run_tools(self):
        for override in ({"expected_package": None}, {"expected_version_code": True}, {"env": {}},
                         {"bundletool": self.jar.with_name("private-missing.jar")}):
            with self.subTest(override=override), self.assertRaises(Blocked) as caught:
                self.probe(**override)
            self.assertNotIn("private", str(caught.exception))
        self.run_tool.assert_not_called()

    def test_incomplete_production_abi_list(self):
        with self.assertRaisesRegex(Blocked, "both split devices"):
            self.probe(expected_abis=["arm64-v8a"])
        self.run_tool.assert_not_called()

    def test_mismatch_before_execution(self):
        self.jar.write_bytes(b"modified")
        with self.assertRaisesRegex(Blocked, "SHA-256"):
            self.probe()
        self.run_tool.assert_not_called()

    def test_redacted_failures_and_cleanup(self):
        for result in (OSError("private"), subprocess.TimeoutExpired("private", 300),
                       subprocess.CompletedProcess("private", 1, b"private", b"private"),
                       subprocess.CompletedProcess("private", 0)):
            with self.subTest(result=result):
                self.run_tool.side_effect = [subprocess.CompletedProcess("keytool", 0), result]
                logs = io.StringIO()
                with redirect_stdout(logs), redirect_stderr(logs), self.assertRaises(Blocked) as caught:
                    self.probe()
                self.assertNotIn("private", str(caught.exception))
                self.assertEqual(logs.getvalue(), "")
                self.assertFalse(self.run_tool.call_args.kwargs["cwd"].exists())
                splits.compare_archives.assert_not_called()

    def test_asset_mismatch_stops_on_arm64(self):
        splits.compare_archives.side_effect = Blocked("split assets differ")
        with self.assertRaisesRegex(Blocked, "^split assets differ$"):
            self.probe()
        splits.compare_archives.assert_called_once()
        self.assertEqual(splits.compare_archives.call_args.kwargs["abi"], "arm64-v8a")
        self.assertEqual(len(self.calls), 2)
        self.assertFalse(self.key.parent.exists())

    def test_no_partial_result_on_second_device(self):
        splits.compare_archives.side_effect = [3, 0]
        with self.assertRaisesRegex(Blocked, "no matched"):
            self.probe()
        self.assertFalse(self.key.parent.exists())


if __name__ == "__main__":
    unittest.main()
