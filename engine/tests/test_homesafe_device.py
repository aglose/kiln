"""Synthetic tests for private Android device qualification. No app launches, builds, JDK, SDK or network."""
import io
import json
import os
from pathlib import Path
import shlex
import subprocess
from subprocess import CompletedProcess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import homesafe
import homesafe_device as hd


def write_xml(path, cases, *, root_tag="testsuite", extra_attrs=None):
    attrs = {"name": "suite", "tests": str(len(cases))}
    if extra_attrs:
        attrs.update(extra_attrs)
    attr_text = " ".join(f'{k}="{v}"' for k, v in attrs.items())
    lines = [f"<{root_tag} {attr_text}>"]
    for cls, name, status, detail in cases:
        if status == "passed":
            lines.append(f'  <testcase classname="{cls}" name="{name}"/>')
        elif status == "skipped":
            lines.append(f'  <testcase classname="{cls}" name="{name}"><skipped/></testcase>')
        elif status == "error":
            lines.append(f'  <testcase classname="{cls}" name="{name}"><error message="{detail}">{detail}</error></testcase>')
        else:
            lines.append(f'  <testcase classname="{cls}" name="{name}"><failure message="{detail}">{detail}</failure></testcase>')
    lines.append(f"</{root_tag}>")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


class DeviceQualificationTests(unittest.TestCase):
    def setUp(self):
        # Script fixtures model the macOS launcher even on Linux CI.
        platform = patch.object(sys, "platform", "darwin")
        platform.start()
        self.addCleanup(platform.stop)
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.apksim_root = self.root / "apksim"
        (self.apksim_root / "scripts").mkdir(parents=True)
        self.apksim_bin = self.apksim_root / "apksim"
        self.apksim_bin.write_text("#!/bin/sh\n# --headless --no-network supported\n", encoding="utf-8")
        self.instrument_script = self.apksim_root / "scripts/instrument.py"
        self.instrument_script.write_text("#!/usr/bin/env python3\n# --grant-permissions\n", encoding="utf-8")

    def make_runner(self, **overrides):
        defaults = dict(
            mode="script",
            instrument_script=self.instrument_script,
            apksim_bin=None,
            grant_permissions="auto",
            test_timeout=90,
            suite_timeout=300,
            e2e_mode="one-process",
            kmp_shards=1,
            extra_args=(),
        )
        defaults.update(overrides)
        return hd.RunnerConfig(**defaults)

    def make_pair(self, kind="e2e", index=1, name="private-suite", target_sdk=37,
                  expected_tests=(), min_tests=1, orchestrator=False):
        suite = hd.SuiteSpec(
            index=index,
            name=name,
            kind=kind,
            module=f":{name}",
            orchestrator=orchestrator,
            target_sdk=target_sdk,
            expected_tests=expected_tests,
            min_tests=min_tests,
        )
        folder = self.root / f"apks-{kind}-{index}"
        folder.mkdir(parents=True, exist_ok=True)
        g_test = folder / "gradle-test.apk"
        k_test = folder / "tandoor-test.apk"
        g_test.write_bytes(b"gradle-test")
        k_test.write_bytes(b"tandoor-test")
        if kind == "e2e":
            g_app = folder / "gradle-app.apk"
            k_app = folder / "tandoor-app.apk"
            g_app.write_bytes(b"gradle-app")
            k_app.write_bytes(b"tandoor-app")
        else:
            g_app, k_app = g_test, k_test
        return hd.ApkPair(suite=suite, gradle_app=g_app, gradle_test=g_test, tandoor_app=k_app, tandoor_test=k_test)

    def test_headless_enforcement_rejects_gui_flags_and_non_headless_binary(self):
        for bad in (["--window", "front"], ["--window=canvas"], ["--float-on-top"],
                    ["--no-headless"], ["--engine", "droidsim"], ["--live-network"],
                    ["--network", "record"], ["--", "--headless"],
                    ["--apksim", "other"], ["--apk=other"]):
            with self.assertRaises(hd.Blocked):
                hd.verify_headless_runner(self.make_runner(extra_args=tuple(bad)))

        no_headless = self.root / "bad-apksim"
        no_headless.write_text("#!/bin/sh\necho --no-network only\n", encoding="utf-8")
        with self.assertRaisesRegex(hd.Blocked, "does not declare --headless"):
            hd.verify_headless_runner(self.make_runner(apksim_bin=no_headless))

        no_net_flag = self.root / "net-apksim"
        no_net_flag.write_text("#!/bin/sh\necho --headless only\n", encoding="utf-8")
        with self.assertRaisesRegex(hd.Blocked, "does not declare --no-network"):
            hd.verify_headless_runner(self.make_runner(apksim_bin=no_net_flag))

        with patch.object(sys, "platform", "linux"):
            with self.assertRaisesRegex(hd.Blocked, "use --apksim-image"):
                hd.verify_headless_runner(self.make_runner())
            hd.verify_headless_runner(hd.RunnerConfig(mode="docker", docker_image="apksim:0.95.0"))

        with patch.dict(os.environ, {
            "APKSIM_WINDOW": "front",
            "APKSIM_FLOAT_ON_TOP": "1",
            "DISPLAY": ":0",
            "ANDROID_KEYSTORE_PASSWORD": "secret",
            "TANDOOR_REMOTE_CACHE_URL": "https://private.invalid",
            "TANDOOR_CMDLINE_TOOLS": "24.0",
            "JAVA_HOME": "/jdk",
            "JAVA_TOOL_OPTIONS": "-Duser.home=/private",
            "_JAVA_OPTIONS": "-Duser.home=/private",
            "JDK_JAVA_OPTIONS": "-Duser.home=/private",
        }):
            work = self.root / "device work"
            env = hd.sanitized_env(work)
            self.assertEqual(env["HOME"], str(work / "home"))
            self.assertEqual(shlex.split(env["JAVA_TOOL_OPTIONS"]), [f"-Duser.home={env['HOME']}"])
            self.assertNotIn("_JAVA_OPTIONS", env)
            self.assertNotIn("JDK_JAVA_OPTIONS", env)
            self.assertNotIn("JAVA_TOOL_OPTIONS", hd.sanitized_env(None))
            self.assertNotIn("APKSIM_WINDOW", env)
            self.assertNotIn("APKSIM_FLOAT_ON_TOP", env)
            self.assertNotIn("DISPLAY", env)
            self.assertNotIn("ANDROID_KEYSTORE_PASSWORD", env)
            self.assertNotIn("TANDOOR_REMOTE_CACHE_URL", env)
            self.assertEqual(env["TANDOOR_CMDLINE_TOOLS"], "24.0")
            self.assertEqual(env["APKSIM_CANVAS_PREVIEW"], "0")
            self.assertEqual(env["APKSIM_TIMINGS"], "off")
            self.assertEqual(env["TANDOOR_STRICT_IMPORT"], "1")
            self.assertTrue(env["PATH"].startswith("/jdk/bin" + os.pathsep))

    def test_grant_permissions_resolution_matches_script_and_docker_versions(self):
        self.assertTrue(hd.resolve_grant_permissions(self.make_runner(grant_permissions="auto")))
        self.assertFalse(hd.resolve_grant_permissions(self.make_runner(grant_permissions="off")))

        old_script = self.root / "old_instrument.py"
        old_script.write_text("#!/usr/bin/env python3\n# legacy runner\n", encoding="utf-8")
        self.assertFalse(hd.resolve_grant_permissions(
            self.make_runner(instrument_script=old_script, grant_permissions="auto")))
        with self.assertRaisesRegex(hd.Blocked, "does not support --grant-permissions"):
            hd.resolve_grant_permissions(self.make_runner(instrument_script=old_script, grant_permissions="on"))

        docker_95 = hd.RunnerConfig(mode="docker", docker_image="ghcr.io/example/apksim:0.95.0",
                                    grant_permissions="auto")
        docker_102 = hd.RunnerConfig(mode="docker", docker_image="ghcr.io/example/apksim:0.102.0",
                                     grant_permissions="auto")
        self.assertFalse(hd.resolve_grant_permissions(docker_95))
        self.assertTrue(hd.resolve_grant_permissions(docker_102))
        self.assertTrue(hd.resolve_grant_permissions(
            hd.RunnerConfig(mode="docker", docker_image="ghcr.io/example/apksim:0.95.0", grant_permissions="on")))

    def test_build_instrument_command_forces_headless_for_script_and_docker(self):
        e2e_pair = self.make_pair(kind="e2e", index=1, name="app-e2e")
        kmp_pair = self.make_pair(kind="kmp", index=1, name="lib-kmp")
        stage = self.root / "stage"
        xml = stage / "results.xml"

        script_runner = self.make_runner(e2e_mode="isolate", kmp_shards=2, apksim_bin=self.apksim_bin)
        cmd_e2e = hd.build_instrument_command(
            script_runner, e2e_pair.tandoor_app, e2e_pair.tandoor_test, xml, e2e_pair.suite, grant_permissions=True)
        self.assertEqual(cmd_e2e[0], sys.executable)
        self.assertIn("--grant-permissions", cmd_e2e)
        self.assertIn("--isolate", cmd_e2e)
        self.assertIn("--apksim", cmd_e2e)
        self.assertEqual(cmd_e2e[-3:], ["--", "--headless", "--no-network"])

        cmd_kmp = hd.build_instrument_command(
            script_runner, kmp_pair.tandoor_app, kmp_pair.tandoor_test, xml, kmp_pair.suite, grant_permissions=False)
        self.assertNotIn("--grant-permissions", cmd_kmp)
        self.assertIn("--shards", cmd_kmp)
        self.assertEqual(cmd_kmp[-3:], ["--", "--headless", "--no-network"])

        docker_runner = hd.RunnerConfig(mode="docker", docker_image="ghcr.io/example/apksim:0.95.0")
        cmd_docker = hd.build_instrument_command(
            docker_runner, kmp_pair.gradle_app, kmp_pair.gradle_test, xml, kmp_pair.suite,
            stage_dir=stage, grant_permissions=False)
        self.assertEqual(cmd_docker[:6], ["docker", "run", "--rm", "--network", "none", "-v"])
        self.assertIn("--entrypoint", cmd_docker)
        self.assertIn("instrument.py", cmd_docker)
        self.assertEqual(cmd_docker[-2:], ["--", "--headless"])
        self.assertNotIn("--no-network", cmd_docker)
        # Self-instrumenting KMP suite stages one test.apk passed as both app and test.
        self.assertEqual(cmd_docker[cmd_docker.index("ghcr.io/example/apksim:0.95.0") + 1:
                                    cmd_docker.index("ghcr.io/example/apksim:0.95.0") + 3],
                         ["test.apk", "test.apk"])
        self.assertTrue((stage / "test.apk").is_file())

    def test_default_isolation_matches_orchestrator_without_parallel_jvms(self):
        runner = hd.build_runner_config(hd.parse_args([
            "source", "--instrument-script", str(self.instrument_script),
            "--apksim-bin", str(self.root / "runner with spaces" / "apksim"),
        ]))
        self.assertEqual(runner.e2e_mode, "auto")
        e2e = self.make_pair(orchestrator=True)
        xml = self.root / "result.xml"

        def command(config, pair):
            return hd.build_instrument_command(config, pair.gradle_app, pair.gradle_test, xml, pair.suite)

        cmd = command(runner, e2e)
        self.assertEqual(cmd.count("--isolate"), 1)
        self.assertEqual(cmd[cmd.index("-j") + 1], "1")
        self.assertEqual(cmd[cmd.index("--prewarm") + 1], "off")
        self.assertIn("--keep-class-errors", cmd)
        self.assertEqual(shlex.split(cmd[cmd.index("--apksim") + 1]), [str(runner.apksim_bin)])
        self.assertEqual(cmd[-3:], ["--", "--headless", "--no-network"])
        self.assertNotIn("--isolate", command(runner, self.make_pair(index=2)))
        self.assertNotIn("--isolate", command(runner, self.make_pair(kind="kmp")))
        self.assertNotIn("--isolate", command(self.make_runner(e2e_mode="one-process"), e2e))

    def test_discover_suites_finds_e2e_and_kmp_and_catches_dropped_kmp_targets(self):
        project = self.root / "proj"
        (project / "features/mod-a").mkdir(parents=True)
        (project / "features/mod-a/build.gradle.kts").write_text("withDeviceTestBuilder {}\n", encoding="utf-8")
        (project / "features/mod-b").mkdir(parents=True)
        (project / "features/mod-b/build.gradle.kts").write_text("// no device tests\n", encoding="utf-8")

        model = {
            "modules": [
                {
                    "path": ":androidApp",
                    "dir": "androidApp",
                    "kind": "androidApplication",
                    "android": {
                        "targetSdk": 37,
                        "tests": {
                            "runner": "androidx.test.runner.AndroidJUnitRunner",
                            "execution": "ANDROIDX_TEST_ORCHESTRATOR",
                        },
                    },
                },
                {
                    "path": ":core",
                    "dir": "core",
                    "kind": "kmpLibrary",
                    "kmp": {"targets": {"android": {"compileSdk": 37, "deviceTest": True}}},
                },
                {
                    "path": ":mod-a",
                    "dir": "features/mod-a",
                    "kind": "kmpLibrary",
                    "kmp": {"targets": {"android": {"compileSdk": 37, "deviceTest": True}}},
                },
                {
                    "path": ":mod-b",
                    "dir": "features/mod-b",
                    "kind": "kmpLibrary",
                    "kmp": {"targets": {"android": {"compileSdk": 37, "deviceTest": False}}},
                },
            ]
        }

        suites = hd.discover_suites(project, model)
        self.assertEqual([(s.kind, s.module, s.orchestrator, s.redacted_id) for s in suites], [
            ("e2e", ":androidApp", True, "e2e#1"),
            ("kmp", ":core", False, "kmp#1"),
            ("kmp", ":mod-a", False, "kmp#2"),
        ])

        self.assertEqual([s.module for s in hd.discover_suites(project, model, suite_kind="e2e")], [":androidApp"])
        self.assertEqual([s.module for s in hd.discover_suites(project, model, suite_kind="kmp")], [":core", ":mod-a"])
        self.assertEqual([s.module for s in hd.discover_suites(project, model, modules=[":mod-a"])], [":mod-a"])

        with self.assertRaisesRegex(hd.Blocked, "unknown requested module"):
            hd.discover_suites(project, model, modules=[":does-not-exist"])

        hd.check_source_coverage(project, suites)
        # An entirely missing module would disappear from both assembly lists.
        partial = hd.discover_suites(project, {"modules": model["modules"][:2]})
        with self.assertRaisesRegex(hd.Blocked, "unrepresented device suite declarations") as error:
            hd.check_source_coverage(project, partial)
        self.assertNotIn("mod-a", str(error.exception))

        # Dropping deviceTest from a module that declares withDeviceTestBuilder must fail discovery.
        model["modules"][2]["kmp"]["targets"]["android"]["deviceTest"] = False
        with self.assertRaisesRegex(hd.Blocked, "missing KMP device test targets"):
            hd.discover_suites(project, model)

        # Missing E2E or KMP suites fails when suite_kind requires them.
        kmp_only = {"modules": [model["modules"][1]]}
        with self.assertRaisesRegex(hd.Blocked, "no E2E device suite"):
            hd.discover_suites(project, kmp_only, suite_kind="all")
        e2e_only = {"modules": [model["modules"][0]]}
        with self.assertRaisesRegex(hd.Blocked, "no KMP device suites"):
            hd.discover_suites(project, e2e_only, suite_kind="all")

    def test_android_library_uses_its_own_task_and_cannot_replace_kmp_coverage(self):
        library = {"path": ":legacy", "dir": "legacy", "kind": "androidLibrary",
                   "android": {"tests": {"runner": "sample.Runner"}}}
        app = {"path": ":app", "dir": "app", "kind": "androidApplication",
               "android": {"tests": {"runner": "sample.Runner"}}}
        model = {"modules": [app, library]}
        with self.assertRaisesRegex(hd.Blocked, "no KMP device suites"):
            hd.discover_suites(self.root, model)
        suites = hd.discover_suites(self.root, model, modules=[":legacy"])
        project = self.root / "project"
        project.mkdir()
        (project / "tandoor.lock").write_bytes(b"locked")
        (project / "test.apk").touch()
        output = self.root / "legacy/build/outputs/apk/androidTest"
        (output / "debug").mkdir(parents=True)
        (output / "stale.apk").touch()
        apk = output / "debug/legacy.apk"
        apk.touch()
        with patch.object(homesafe, "run") as gradle, patch.object(homesafe, "tandoor", return_value={"testApk": "test.apk"}):
            pair, = hd.assemble_pairs(project, self.root, suites, {}, lock_bytes=b"locked")
            self.assertEqual(gradle.call_args.args[2][-1], ":legacy:assembleDebugAndroidTest")
            self.assertNotIn("assembleAndroidDeviceTest", gradle.call_args.args[2])
            self.assertEqual((pair.gradle_app, pair.gradle_test), (apk, apk))
            apk.unlink()
            with self.assertRaisesRegex(hd.Blocked, "expected 1 APK"):
                hd.assemble_pairs(project, self.root, suites, {}, lock_bytes=b"locked")

        (self.root / "legacy/build.gradle.kts").write_text("withDeviceTestBuilder {}")
        with self.assertRaisesRegex(hd.Blocked, "unrepresented device suite"):
            hd.check_source_coverage(self.root, suites)

    def test_qualify_pairs_passes_only_when_both_tools_pass_exact_inventory(self):
        e2e = self.make_pair(kind="e2e", index=1, name="secret-e2e", expected_tests=("sample.E2eTest#launch",))
        kmp = self.make_pair(kind="kmp", index=1, name="secret-kmp")
        runner = self.make_runner()
        seen_cmds = []

        def fake_run(cmd, **kwargs):
            seen_cmds.append(cmd)
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            if "apks-e2e" in cmd[2]:
                write_xml(xml_path, [
                    ("sample.E2eTest", "launch", "passed", ""),
                    ("sample.E2eTest", "signIn", "passed", ""),
                ])
            else:
                write_xml(xml_path, [("sample.KmpTest", "model", "passed", "")])
            return CompletedProcess(cmd, 0, b"", b"")

        report_path = self.root / "report.json"
        with patch.object(hd.subprocess, "run", side_effect=fake_run):
            verdicts = hd.qualify_pairs([e2e, kmp], runner, self.root / "work", {}, report_path=report_path)

        self.assertEqual(len(verdicts), 2)
        self.assertTrue(all(v.passed for v in verdicts))
        self.assertEqual(len(seen_cmds), 4)
        for cmd in seen_cmds:
            self.assertEqual(cmd[-3:], ["--", "--headless", "--no-network"])
            self.assertIn("--grant-permissions", cmd)
        report = json.loads(report_path.read_text(encoding="utf-8"))
        self.assertTrue(report["ok"])
        self.assertTrue(report["headless"])
        self.assertTrue(report["no_network"])
        self.assertFalse(any(v["isolated"] for v in report["suites"]))
        self.assertEqual(report["totals"]["passed_both"], 3)
        # Redacted by default: private suite names must not appear in report JSON.
        self.assertNotIn("secret-e2e", report_path.read_text(encoding="utf-8"))
        self.assertNotIn("sample.E2eTest", report_path.read_text(encoding="utf-8"))

    def test_shared_timeouts_do_not_imply_denied_permissions(self):
        pair = self.make_pair(kind="e2e", index=1, name="private-app-e2e", target_sdk=37)
        runner = self.make_runner(grant_permissions="off")
        report_path = self.root / "shared-timeout-report.json"

        def fake_run(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            write_xml(xml_path, [
                ("private.AppTest", "coldLaunch", "passed", ""),
                ("private.AppTest", "signInFlow", "failed", "Timed out after 30s waiting for shell\n--- Last requests to the fake server ---\n  \n--- Unhandled ---"),
                ("private.AppTest", "deepLinkFlow", "failed", "Timed out after 30s waiting for screen\n--- Last requests to the fake server ---\nGET private\n--- Unhandled ---"),
            ])
            return CompletedProcess(cmd, 1, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=fake_run):
            with self.assertRaises(hd.Blocked) as error:
                hd.qualify_pairs([pair], runner, self.root / "work", {}, report_path=report_path)

        message = str(error.exception)
        self.assertIn("shared_failures=2", message)
        self.assertIn("timeouts=2/2", message)
        self.assertNotIn("permission", message)
        self.assertIn("empty_request_logs_both=1", message)
        self.assertIn("test-assertion-timeout", message)
        # Never leak private names or messages in CI error text.
        self.assertNotIn("private", message)
        self.assertNotIn("signInFlow", message)
        self.assertNotIn("shell", message)

        report = json.loads(report_path.read_text(encoding="utf-8"))
        self.assertFalse(report["ok"])
        self.assertEqual(report["totals"]["shared_failures"], 2)
        self.assertEqual(report["totals"]["shared_timeouts"], 2)
        self.assertEqual(report["totals"]["shared_empty_request_logs"], 1)
        self.assertIn("shared-timeout-empty-fake-server-log", report["hints"])
        self.assertNotIn("private", json.dumps(report))

    def test_fails_on_missing_tests_multiplicity_and_expected_tests(self):
        pair = self.make_pair(kind="kmp", index=1, name="core-lib", expected_tests=("sample.T#mustRun",))
        runner = self.make_runner()

        # Missing test in Tandoor + missing expected test.
        def missing_in_tandoor(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            if "gradle" in cmd[2]:
                write_xml(xml_path, [("sample.T", "one", "passed", ""), ("sample.T", "two", "passed", "")])
            else:
                write_xml(xml_path, [("sample.T", "one", "passed", "")])
            return CompletedProcess(cmd, 0, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=missing_in_tandoor):
            with self.assertRaises(hd.Blocked) as err:
                hd.qualify_pairs([pair], runner, self.root / "w1", {})
            self.assertIn("missing=1/0/1", str(err.exception))
            self.assertIn("missing-in-tandoor", str(err.exception))
            self.assertIn("missing-expected-tests", str(err.exception))

        # Multiplicity mismatch: 2 runs in Gradle vs 1 in Tandoor.
        pair_no_exp = self.make_pair(kind="kmp", index=2, name="dup-lib")

        def multiplicity_drift(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            if "gradle" in cmd[2]:
                write_xml(xml_path, [("sample.T", "dup", "passed", ""), ("sample.T", "dup", "passed", "")])
            else:
                write_xml(xml_path, [("sample.T", "dup", "passed", "")])
            return CompletedProcess(cmd, 0, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=multiplicity_drift):
            with self.assertRaisesRegex(hd.Blocked, "missing=1/0/0"):
                hd.qualify_pairs([pair_no_exp], runner, self.root / "w2", {})

        # Empty suite fails even with exit code 0.
        def empty_suite(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            write_xml(xml_path, [])
            return CompletedProcess(cmd, 0, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=empty_suite):
            with self.assertRaisesRegex(hd.Blocked, "gradle-missing-tests;tandoor-missing-tests"):
                hd.qualify_pairs([pair_no_exp], runner, self.root / "w3", {})

    def test_fails_on_skipped_tests_process_timeouts_synthetic_crashes_and_tandoor_regressions(self):
        pair = self.make_pair(kind="kmp", index=1, name="suite-a")
        runner = self.make_runner()

        # Shared skip MUST fail.
        def shared_skip(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            write_xml(xml_path, [("sample.T", "ok", "passed", ""), ("sample.T", "skipMe", "skipped", "")])
            return CompletedProcess(cmd, 0, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=shared_skip):
            with self.assertRaisesRegex(hd.Blocked, r"skipped=1/1.*skipped-tests"):
                hd.qualify_pairs([pair], runner, self.root / "w-skip", {})

        # Subprocess TimeoutExpired MUST fail and hint runner-inactivity-timeout.
        def proc_timeout(cmd, **kwargs):
            if "tandoor" in cmd[2]:
                raise subprocess.TimeoutExpired(cmd, 300)
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            write_xml(xml_path, [("sample.T", "ok", "passed", "")])
            return CompletedProcess(cmd, 0, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=proc_timeout):
            with self.assertRaises(hd.Blocked) as err:
                hd.qualify_pairs([pair], runner, self.root / "w-to", {})
            self.assertIn("tandoor-process-timeout", str(err.exception))
            self.assertIn("runner-inactivity-timeout", str(err.exception))

        # Synthetic crash entry from instrument.py MUST fail.
        def crash_entry(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            write_xml(xml_path, [("(run)", "suite-a", "failed", "process crashed")])
            return CompletedProcess(cmd, 1, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=crash_entry):
            with self.assertRaisesRegex(hd.Blocked, "gradle-synthetic-crash"):
                hd.qualify_pairs([pair], runner, self.root / "w-crash", {})

        # Tandoor-only failure MUST fail and hint tandoor-regression.
        def tandoor_regression(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            status = "failed" if "tandoor" in cmd[2] else "passed"
            write_xml(xml_path, [("sample.T", "onlyTandoor", status, "boom")])
            return CompletedProcess(cmd, 1 if status == "failed" else 0, b"", b"")

        with patch.object(hd.subprocess, "run", side_effect=tandoor_regression):
            with self.assertRaises(hd.Blocked) as err:
                hd.qualify_pairs([pair], runner, self.root / "w-reg", {})
            self.assertIn("tandoor_only=1", str(err.exception))
            self.assertIn("tandoor-regression", str(err.exception))

    def test_load_pairs_manifest_validates_distinct_apks_and_required_kinds(self):
        e2e = self.make_pair(kind="e2e", index=1, name="e2e")
        kmp = self.make_pair(kind="kmp", index=1, name="kmp")
        manifest = self.root / "pairs.json"
        manifest.write_text(json.dumps({
            "suites": [
                {
                    "name": "e2e",
                    "kind": "e2e",
                    "target_sdk": 37,
                    "expected_tests": ["sample.E2e#a"],
                    "gradle": {"app": str(e2e.gradle_app), "test": str(e2e.gradle_test)},
                    "tandoor": {"app": str(e2e.tandoor_app), "test": str(e2e.tandoor_test)},
                },
                {
                    "name": "kmp",
                    "kind": "kmp",
                    "gradle": {"test": str(kmp.gradle_test)},
                    "tandoor": {"test": str(kmp.tandoor_test)},
                },
            ]
        }), encoding="utf-8")

        loaded = hd.load_pairs_manifest(manifest)
        self.assertEqual(len(loaded), 2)
        self.assertEqual(loaded[1].gradle_app, loaded[1].gradle_test)
        self.assertEqual(loaded[1].tandoor_app, loaded[1].tandoor_test)

        # Same file for Gradle and Tandoor must be rejected.
        same_manifest = self.root / "same.json"
        same_manifest.write_text(json.dumps({
            "suites": [{
                "name": "kmp",
                "kind": "kmp",
                "gradle": {"test": str(kmp.gradle_test)},
                "tandoor": {"test": str(kmp.gradle_test)},
            }]
        }), encoding="utf-8")
        with self.assertRaisesRegex(hd.Blocked, "must be distinct files"):
            hd.load_pairs_manifest(same_manifest, suite_kind="kmp")

        # Forbidden GUI flag inside manifest instrument_args must be rejected.
        gui_manifest = self.root / "gui.json"
        gui_manifest.write_text(json.dumps({
            "suites": [{
                "name": "kmp",
                "kind": "kmp",
                "instrument_args": ["--window", "front"],
                "gradle": {"test": str(kmp.gradle_test)},
                "tandoor": {"test": str(kmp.tandoor_test)},
            }]
        }), encoding="utf-8")
        with self.assertRaisesRegex(hd.Blocked, "forbidden non-headless flag"):
            hd.load_pairs_manifest(gui_manifest, suite_kind="kmp")

    def test_qualify_source_orchestrates_strict_import_assembly_and_device_runs(self):
        commands = []
        model = {
            "modules": [
                {
                    "path": ":androidApp",
                    "dir": "androidApp",
                    "kind": "androidApplication",
                    "android": {
                        "targetSdk": 37,
                        "tests": {
                            "runner": "androidx.test.runner.AndroidJUnitRunner",
                            "execution": "ANDROIDX_TEST_ORCHESTRATOR",
                        },
                    },
                },
                {
                    "path": ":shared",
                    "dir": "shared",
                    "kind": "kmpLibrary",
                    "kmp": {"targets": {"android": {"compileSdk": 37, "deviceTest": True}}},
                },
                {
                    "path": ":legacyLib",
                    "dir": "legacyLib",
                    "kind": "androidLibrary",
                    "android": {"compileSdk": 37, "tests": {"runner": "androidx.test.runner.AndroidJUnitRunner"}},
                },
            ]
        }

        def fake_homesafe_run(args, cwd, **kwargs):
            commands.append((args, cwd))
            if args[0] == "git":
                dest = Path(args[-1])
                dest.mkdir(parents=True)
                (dest / "shared").mkdir()
                (dest / "shared/build.gradle.kts").write_text("withDeviceTestBuilder {}\n", encoding="utf-8")
                return CompletedProcess(args, 0, b"", b"")
            if args[:2] == ["tandoor", "import"]:
                (cwd / "tandoor.xdl").write_text("project {}\n", encoding="utf-8")
                (cwd / "tandoor.lock").write_text("[import scope]\nandroid\n", encoding="utf-8")
                (cwd / ".tandoor").mkdir(exist_ok=True)
                (cwd / ".tandoor/gradle.json").write_text(json.dumps(model), encoding="utf-8")
                return CompletedProcess(args, 0, json.dumps(dict(ok=True, variant="debug", gaps=[], order=[])), b"")
            if args[:2] == ["tandoor", "check"]:
                return CompletedProcess(args, 0, json.dumps(dict(ok=True, variant="debug", gaps=[], order=[])), b"")
            if args[0] == "./gradlew":
                for rel in (
                    "androidApp/build/outputs/apk/debug/app-debug.apk",
                    "androidApp/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk",
                    "shared/build/outputs/apk/androidTest/shared-androidTest.apk",
                    "legacyLib/build/outputs/apk/androidTest/debug/legacyLib-debug-androidTest.apk",
                ):
                    out = cwd / rel
                    out.parent.mkdir(parents=True, exist_ok=True)
                    out.write_bytes(b"gradle")
                return CompletedProcess(args, 0, b"", b"")
            if args[:2] == ["tandoor", "device-test"]:
                mod = args[2]
                if mod == ":androidApp":
                    (cwd / "tandoor-app.apk").write_bytes(b"tandoor-app")
                    (cwd / "tandoor-e2e-test.apk").write_bytes(b"tandoor-e2e-test")
                    return CompletedProcess(args, 0, json.dumps(dict(
                        ok=True, apk="tandoor-app.apk", testApk="tandoor-e2e-test.apk", orchestrator=True)), b"")
                stem = mod.lstrip(":")
                (cwd / f"tandoor-{stem}-test.apk").write_bytes(f"tandoor-{stem}-test".encode())
                return CompletedProcess(args, 0, json.dumps(dict(
                    ok=True, testApk=f"tandoor-{stem}-test.apk")), b"")
            raise AssertionError(f"unexpected homesafe command: {args}")

        device_cmds = []

        def fake_all(args, cwd, **kwargs):
            if "--xml" in args:
                device_cmds.append(args)
                xml_path = Path(args[args.index("--xml") + 1])
                write_xml(xml_path, [("sample.Suite", "ok", "passed", "")])
                return CompletedProcess(args, 0, b"", b"")
            return fake_homesafe_run(args, cwd, **kwargs)

        runner = self.make_runner()
        with patch.object(subprocess, "run", side_effect=fake_all), \
                patch.object(homesafe, "compare") as compare:
            verdicts = hd.qualify_source(
                self.root, self.root / "work", runner, verify_app_apk=True)

        self.assertEqual(len(verdicts), 3)
        self.assertTrue(all(v.passed for v in verdicts))
        report = hd.format_report(verdicts, grant_permissions=True, runner=runner)
        self.assertEqual([s["android_library"] for s in report["suites"]], [False, True, False])
        self.assertEqual(len(device_cmds), 6)
        for cmd in device_cmds:
            self.assertEqual(cmd[-3:], ["--", "--headless", "--no-network"])
        compare.assert_called_once()
        # Gradle assembled KMP, androidLibrary, and E2E tasks without build cache in one invocation.
        gradlew_cmd = next(args for args, _ in commands if args[0] == "./gradlew")
        self.assertIn("--no-build-cache", gradlew_cmd)
        self.assertIn("assembleAndroidDeviceTest", gradlew_cmd)
        self.assertIn(":androidApp:assembleDebug", gradlew_cmd)
        self.assertIn(":androidApp:assembleDebugAndroidTest", gradlew_cmd)
        self.assertIn(":legacyLib:assembleDebugAndroidTest", gradlew_cmd)
        # Tandoor passed --orchestrator for :androidApp and omitted it for library suites.
        tandoor_dt = [args for args, _ in commands if args[:2] == ["tandoor", "device-test"]]
        self.assertEqual(len(tandoor_dt), 3)
        self.assertIn("--orchestrator", tandoor_dt[0])
        self.assertNotIn("--orchestrator", tandoor_dt[1])
        self.assertNotIn("--orchestrator", tandoor_dt[2])

    def test_cli_include_test_names_only_writes_to_report_never_stdout(self):
        e2e = self.make_pair(kind="e2e", index=1, name="private-e2e")
        kmp = self.make_pair(kind="kmp", index=1, name="private-kmp")
        manifest = self.root / "pairs.json"
        manifest.write_text(json.dumps({
            "suites": [
                {
                    "name": "private-e2e",
                    "kind": "e2e",
                    "gradle": {"app": str(e2e.gradle_app), "test": str(e2e.gradle_test)},
                    "tandoor": {"app": str(e2e.tandoor_app), "test": str(e2e.tandoor_test)},
                },
                {
                    "name": "private-kmp",
                    "kind": "kmp",
                    "gradle": {"test": str(kmp.gradle_test)},
                    "tandoor": {"test": str(kmp.tandoor_test)},
                },
            ]
        }), encoding="utf-8")
        report_path = self.root / "local-report.json"

        def fake_run(cmd, **kwargs):
            xml_path = Path(cmd[cmd.index("--xml") + 1])
            write_xml(xml_path, [("private.SecretTest", "check", "passed", "")])
            return CompletedProcess(cmd, 0, b"", b"")

        stdout = io.StringIO()
        with patch.object(hd.subprocess, "run", side_effect=fake_run), \
                patch.object(sys, "stdout", stdout):
            hd.main([
                "--pairs", str(manifest),
                "--instrument-script", str(self.instrument_script),
                "--report", str(report_path),
                "--include-test-names",
            ])

        self.assertIn("Headless Android device qualification passed", stdout.getvalue())
        self.assertNotIn("private", stdout.getvalue())
        self.assertNotIn("SecretTest", stdout.getvalue())
        report = json.loads(report_path.read_text(encoding="utf-8"))
        self.assertEqual(report["suites"][0]["name"], "private-e2e")


if __name__ == "__main__":
    unittest.main()
