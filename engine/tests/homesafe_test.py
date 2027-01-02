"""Synthetic tests for the private Android gate. No project, JDK, SDK or network needed."""
import json
import os
from pathlib import Path
from subprocess import CompletedProcess, run
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile

import homesafe


def write_suite(folder, *names):
    folder.mkdir(parents=True, exist_ok=True)
    xml = folder / "TEST-sample.xml"
    cases = "".join(f'<testcase classname="private.Sample" name="{name}"/>' for name in names)
    xml.write_text(f'<testsuite tests="{len(names)}" failures="0" errors="0" skipped="0">{cases}</testsuite>')
    return xml


def host_fixture(reference, project):
    report = dict(ok=True, passed=4, failed=0, skipped=0, modules=[])
    for path, task, names in [("features/feature", "testAndroidHostTest", ["a", "a", "b"]),
                              ("fake-frigate", "test", ["server"])]:
        module = Path(path).name
        write_suite(reference / path / "build/test-results" / task, *names)
        folder = project / ".tandoor/debug" / (module + "@test") / "results"
        write_suite(folder, *reversed(names))
        report["modules"].append(dict(module=":" + module, same=False, passed=len(names),
                                      failed=0, skipped=0, xml=str(folder)))
    return report


class Readiness(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()

    def test_import_uses_one_isolated_home_for_gradle_and_native_checks(self):
        work = self.root / "runner with spaces"
        inherited = {"HOME": "/private", "JAVA_TOOL_OPTIONS": "-Duser.home=/private",
                     "_JAVA_OPTIONS": "-Duser.home=/private", "JDK_JAVA_OPTIONS": "-Xmx256m",
                     "GRADLE_OPTS": "-Duser.home=/private", "XDG_CONFIG_HOME": "/private/config"}
        with patch.dict(os.environ, inherited), patch.object(homesafe, "checkout"), \
                patch.object(homesafe, "tandoor", side_effect=homesafe.Blocked("stop")) as command:
            with self.assertRaisesRegex(homesafe.Blocked, "stop"):
                homesafe.gate(self.root, work, "debug", None, True)
            self.assertEqual(os.environ["HOME"], "/private")
        env = command.call_args.args[1]
        self.assertEqual(env["HOME"], str(work / "home"))
        self.assertTrue((work / "home").is_dir())
        self.assertEqual(env["JAVA_TOOL_OPTIONS"], f'"-Duser.home={work / "home"}"')
        self.assertEqual(env["GRADLE_OPTS"], "-Dorg.gradle.daemon=false")
        for name in ("_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "XDG_CONFIG_HOME"):
            self.assertNotIn(name, env)

    def test_home_cannot_add_jvm_flags(self):
        for name in ('private" -Dother="value', "private\nvalue"):
            with self.assertRaisesRegex(homesafe.Blocked, "^unsupported build home path$"):
                homesafe.isolate_build_home({}, self.root / name)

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

        # Committed nested tandoor.xdl fails fresh-checkout validation.
        (source / "androidApp/tandoor.xdl").write_text("androidApplication {}")
        git("add", "androidApp/tandoor.xdl")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "tandoor")
        with self.assertRaisesRegex(homesafe.Blocked, "fresh Gradle checkout"):
            homesafe.checkout(source, self.root / "not-fresh", env, None)

        def commit_model():
            git("add", "tandoor.lock", "tandoor.xdl", "androidApp/tandoor.xdl")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "commit", "-m", "model")

        (source / "tandoor.xdl").write_text("project {}")
        lock = source / "tandoor.lock"
        lock.write_text("v1\n[import]\nrelease\nstamp\n[import scope]\nandroid\n")
        commit_model()
        with self.assertRaisesRegex(homesafe.Blocked, "fresh Gradle checkout"):
            homesafe.checkout(source, self.root / "wrong-variant", env, None)
        lock.write_text(lock.read_text().replace("release", "debug"))
        commit_model()
        fresh = self.root / "reimport"
        homesafe.checkout(source, fresh, env, None)
        self.assertFalse((fresh / "tandoor.lock").exists())
        self.assertFalse(list(fresh.rglob("tandoor.xdl")))
        self.assertEqual((fresh / "androidApp/build.gradle.kts").read_text(), "tracked")
        self.assertTrue(lock.is_file())
        self.assertTrue((source / "androidApp/tandoor.xdl").is_file())
        # A model written by hand has no import record, only the scope.
        lock.write_text("v1\n[import scope]\nall\n")
        commit_model()
        with self.assertRaisesRegex(homesafe.Blocked, "fresh Gradle checkout"):
            homesafe.checkout(source, self.root / "wrong-scope", env, None)
        lock.write_text("v1\n[import scope]\nandroid\n")
        commit_model()
        owned = self.root / "owned"
        homesafe.checkout(source, owned, env, None)
        self.assertFalse((owned / "tandoor.lock").exists())
        self.assertFalse(list(owned.rglob("tandoor.xdl")))
        (source / "androidApp/tandoor.xdl").unlink()
        (source / "androidApp/tandoor.xdl").symlink_to("build.gradle.kts")
        commit_model()
        with self.assertRaisesRegex(homesafe.Blocked, "regular Android debug"):
            homesafe.checkout(source, self.root / "linked", env, None)

    def test_refusal_redacts_private_values_and_skips_build(self):
        result = CompletedProcess([], 1, json.dumps({
            "ok": False, "errors": [
                {"message": "Android-only import differs from Gradle:"},
                {"message": "- private/project: devCompileOnly, secret"},
            ]
        }), "private")
        with patch.object(homesafe.subprocess, "run", return_value=result) as mocked, \
                patch.object(homesafe, "checkout"), \
                patch.dict(os.environ, JAVA_HOME="/jdk", TANDOOR_REMOTE_CACHE_URL="private",
                           ANDROID_KEYSTORE_PASSWORD="secret"):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.gate(self.root, self.root, "release", None, True)
            self.assertIn("errors={'hot-reload': 1}", str(error.exception))
            self.assertNotIn("private", str(error.exception))
            self.assertNotIn("secret", str(error.exception))
            self.assertEqual(mocked.call_count, 1)
            self.assertEqual(mocked.call_args.args[0],
                             ["tandoor", "import", "--android-only", "--variant", "release", "--json"])
            env = mocked.call_args.kwargs["env"]
            self.assertNotIn("TANDOOR_REMOTE_CACHE_URL", env)
            self.assertNotIn("ANDROID_KEYSTORE_PASSWORD", env)
            self.assertEqual(env["TANDOOR_STRICT_IMPORT"], "1")
            self.assertEqual(env["ANDROID_USER_HOME"], str(self.root / "android-home"))
            self.assertTrue(env["PATH"].startswith("/jdk/bin" + os.pathsep))

    def test_signer_errors_use_a_fixed_label_without_exposing_the_alias(self):
        errors = [
            "the key privateCompose: only RSA keys are supported, and this one cannot be read as one (private)",
            "the key private: its certificate belongs to another key",
            "the key private: there is no certificate for it",
            "cannot read the certificate of the key",
            "there is no key with the alias privateCompose; the keystore has hiddenRoom, hiddenKSP",
            "the protection of the key is not known",
            "the key is damaged",
            "the password of the key private is wrong",
            "cannot sign: private",
            "cannot sign the APK: private",
        ]
        report = {"ok": False, "failed": [
            {"step": ":androidApp bundle", "errors": [{"message": message} for message in errors]},
        ]}
        with patch.object(homesafe.subprocess, "run", return_value=CompletedProcess([], 1, json.dumps(report))):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.tandoor(self.root, {}, "build", "release", ":androidApp", "--bundle", "--once", "--locked")
        self.assertIn("errors={'signing': 10}", str(error.exception))
        self.assertNotIn("private", str(error.exception))
        self.assertNotIn("hidden", str(error.exception))
        self.assertEqual(homesafe.classify_message("unsupported RSA key type in a map"), "other")

    def test_release_step_labels_use_the_operation_only(self):
        for step, label in (
            (":androidApp shrink", "r8"),
            (":androidApp profile rules", "r8"),
            (":androidApp profile", "other"),
            (":androidApp bundle", "package"),
            (":androidApp link", "resources"),
            (":androidApp bundle resources", "resources"),
            (":androidApp small resources", "resources"),
            (":androidApp library dex", "dex"),
            (":androidApp java files", "java"),
            (":androidApp compose groups", "compose"),
            (":androidApp compose mapping", "compose"),
            (":compose:kotlinSign bundle", "package"),
            ("org.example:compose:1.0 res", "resources"),
            (":ksp:resources javac", "java"),
            (":androidApp class index", "other"),
            (":androidApp step shrink", "other"),
            (":private:sign", "other"),
            ("profile rules", "r8"),
            ("R8", "r8"),
        ):
            with self.subTest(step=step):
                self.assertEqual(homesafe.classify_step(step), label)

    def test_build_failure_and_cli_errors_are_classified_and_redacted(self):
        build_fail = CompletedProcess([], 1, json.dumps({
            "ok": False,
            "failed": [
                {"step": ":privateFeature kotlin", "errors": [{"message": "private/Secret.kt: KSP processor failed"}]},
                {"step": ":androidApp d8", "errors": [{"message": "private/Bad.class: dex error"}]},
                {"step": ":privateCompose shrink", "errors": [{"message": "private rule"}]},
                {"step": ":privateSign bundle", "errors": [{"message": "private path"}]},
            ],
        }))
        with patch.object(homesafe.subprocess, "run", return_value=build_fail):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.tandoor(self.root, {}, "build", "debug", ":androidApp", "--once", "--locked")
            text = str(error.exception)
            self.assertIn("failed={'kotlin': 1, 'dex': 1, 'r8': 1, 'package': 1}", text)
            self.assertIn("'processor': 1", text)
            self.assertNotIn("private", text)
            self.assertNotIn("Secret", text)

        unknown_opt = CompletedProcess([], 1, json.dumps({
            "ok": False, "errors": [{"message": "unknown option --android-only\ntandoor build ..."}]
        }))
        with patch.object(homesafe.subprocess, "run", return_value=unknown_opt):
            with self.assertRaisesRegex(homesafe.Blocked, "'cli': 1"):
                homesafe.tandoor(self.root, {}, "import", "debug", "--android-only")

        scope_err = CompletedProcess([], 1, json.dumps({
            "ok": False, "errors": [{"message": ":private depends on :desktop, which is outside the Android import"}]
        }))
        with patch.object(homesafe.subprocess, "run", return_value=scope_err):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.tandoor(self.root, {}, "import", "debug", "--android-only")
            self.assertIn("'android-scope': 1", str(error.exception))
            self.assertNotIn("private", str(error.exception))
            self.assertNotIn("desktop", str(error.exception))

        invalid_json = CompletedProcess([], 137, b"")
        with patch.object(homesafe.subprocess, "run", return_value=invalid_json):
            with self.assertRaisesRegex(homesafe.Blocked, r"no valid JSON report \(exit=137\)"):
                homesafe.tandoor(self.root, {}, "import", "debug", "--android-only")

        with patch.object(homesafe.subprocess, "run", side_effect=FileNotFoundError):
            with self.assertRaisesRegex(homesafe.Blocked, "executable not found"):
                homesafe.tandoor(self.root, {}, "import", "debug", "--android-only")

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
                homesafe.tandoor(self.root, {}, "check", "debug", "--android-only")

    def test_host_multiplicity_and_module_must_match_without_disclosing_names(self):
        reference, project = self.root / "ref", self.root / "project"
        report = host_fixture(reference, project)
        self.assertEqual(homesafe.compare_hosts(reference, project, report), 4)
        entry = report["modules"][0]
        entry["module"] = ":other"
        with self.assertRaisesRegex(homesafe.Blocked, "missing=3, extra=3"):
            homesafe.compare_hosts(reference, project, report)
        entry["module"] = ":feature"
        write_suite(Path(entry["xml"]), "a", "b", "b")
        with self.assertRaisesRegex(homesafe.Blocked, "missing=1, extra=1") as error:
            homesafe.compare_hosts(reference, project, report)
        self.assertNotIn("private", str(error.exception))

    def test_bundle_signing_stages_require_exact_messages(self):
        for stage in ("store", "entry", "certificate", "operation"):
            message = f"JDK bundle signing failed ({stage})"
            self.assertEqual(homesafe.classify_message(message), f"signing-{stage}")
            self.assertEqual(homesafe.classify_message(message + " private"), "signing")
        self.assertEqual(homesafe.classify_message("JDK bundle signing failed (private)"), "signing")
        self.assertEqual(homesafe.classify_message("private keystore"), "signing")

    def test_hosts_reject_stale_inconsistent_or_empty_reports(self):
        reference, project = self.root / "ref", self.root / "project"
        report = host_fixture(reference, project)
        entry = report["modules"][0]
        for change in (dict(same=True), dict(skipped=1), dict(passed=4), dict(xml=str(reference))):
            bad = dict(report, modules=[dict(entry, **change), report["modules"][1]])
            with self.assertRaises(homesafe.Blocked):
                homesafe.compare_hosts(reference, project, bad)
        with self.assertRaises(homesafe.Blocked):
            homesafe.compare_hosts(reference, project, dict(report, passed=0))
        for file in (reference / "fake-frigate", reference / "features"):
            next(file.rglob("TEST-*.xml")).unlink()
            with self.assertRaisesRegex(homesafe.Blocked, "missing"):
                homesafe.compare_hosts(reference, project, report)

    def test_junit_rejects_skips_failures_truncation_and_missing_names(self):
        xml = write_suite(self.root, "name")
        good = xml.read_text()
        for bad in [good[:-1], good.replace('tests="1"', 'tests="0"'), good.replace('name="name"', ''),
                    good.replace('skipped="0"', 'skipped="1"'),
                    *(good.replace("/>", f"><{tag}/></testcase>") for tag in ("skipped", "failure", "error"))]:
            xml.write_text(bad)
            with self.assertRaises(homesafe.Blocked):
                homesafe.host_cases(self.root)
        failure = CompletedProcess([], 1, json.dumps(dict(ok=False, failed=1, failures=[dict(name="private")])))
        with patch.object(homesafe.subprocess, "run", return_value=failure):
            with self.assertRaises(homesafe.Blocked) as error:
                homesafe.tandoor(self.root, {}, "test", "debug")
            self.assertNotIn("private", str(error.exception))

    def test_gate_uses_distinct_trees_and_checks_lock_before_parity(self):
        commands = []
        envs = []

        def fake(args, cwd, **options):
            commands.append((args, cwd))
            envs.append(options.get("env", {}))
            if args[0] == "git":
                Path(args[-1]).mkdir()
            if args[:2] == ["tandoor", "import"]:
                (cwd / "tandoor.xdl").write_text("project {}\n")
                (cwd / "tandoor.lock").write_text("[import]\ndebug\nstamp\n\n[import scope]\nandroid\n")
                (cwd / ".tandoor").mkdir(exist_ok=True)
                (cwd / ".tandoor/gradle.json").write_text("{}")
            if ":androidApp:assembleDebug" in args:
                folder = cwd / "androidApp/build/outputs/apk/debug"
                folder.mkdir(parents=True)
                (folder / "reference.apk").touch()
            if args[:2] == ["tandoor", "build"]:
                (cwd / "debug.apk").touch()
            if args[:2] == ["tandoor", "test"]:
                return CompletedProcess(args, 0, json.dumps(host_fixture(cwd.parent / "reference", cwd)))
            return CompletedProcess(args, 0, json.dumps(dict(ok=True, variant="debug", gaps=[], order=[],
                                                            signed=True, apk="debug.apk")))

        lint = Mock()
        with patch.object(homesafe.subprocess, "run", side_effect=fake), patch.object(homesafe, "compare") as compare, \
                patch.dict("sys.modules", homesafe_lint=SimpleNamespace(check_lint=lint)):
            self.assertEqual(homesafe.gate(self.root, self.root, "debug", None, False, lint=True), 4)
            self.assertEqual([args[1] for args, _ in commands],
                             ["clone", "import", "check", "--no-daemon", "build", "--no-daemon", "test"])
            self.assertIn("--android-only", commands[1][0])
            self.assertIn("--android-only", commands[2][0])
            self.assertIn("--offline", commands[2][0])
            self.assertIn("--no-scan", commands[3][0])
            self.assertIn("--locked", commands[4][0])
            self.assertNotIn("--android-only", commands[4][0])
            self.assertNotEqual(commands[4][1], commands[3][1])
            self.assertEqual(commands[5][1], commands[3][1])
            self.assertEqual(commands[6][1], commands[4][1])
            self.assertEqual(commands[5][0][-3:], [":fake-frigate:test", "testAndroidHostTest", "--continue"])
            self.assertIn("--no-build-cache", commands[5][0])
            self.assertEqual(commands[6][0][2:5], ["--again", "--once", "--locked"])
            lint.assert_called_once_with(commands[3][1], commands[4][1], envs[4],
                                         homesafe.run, homesafe.tandoor, homesafe.Blocked)
            self.assertEqual(envs[3]["ANDROID_USER_HOME"], envs[4]["ANDROID_USER_HOME"])
            self.assertTrue((self.root / "android-home").is_dir())
            compare.assert_called_once()

    def test_gate_rejects_missing_import_artifacts_and_mutated_lock(self):
        def make_fake(*, pending=False, scoped=True, mutate_in=None):
            def fake(args, cwd, **options):
                if args[0] == "git":
                    Path(args[-1]).mkdir()
                if args[:2] == ["tandoor", "import"]:
                    (cwd / "tandoor.xdl").write_text("project {}\n")
                    (cwd / "tandoor.lock").write_text("[import scope]\nandroid\n" if scoped else "v1\n")
                    (cwd / ".tandoor").mkdir(exist_ok=True)
                    (cwd / ".tandoor/gradle.json").write_text("{}")
                    if pending:
                        (cwd / ".tandoor/import-pending").write_text("pending")
                if mutate_in and args[:2] == ["tandoor", mutate_in]:
                    (cwd / "tandoor.lock").write_text("v2\n")
                if ":androidApp:assembleDebug" in args:
                    folder = cwd / "androidApp/build/outputs/apk/debug"
                    folder.mkdir(parents=True)
                    (folder / "reference.apk").touch()
                if args[:2] == ["tandoor", "build"]:
                    (cwd / "debug.apk").touch()
                if args[:2] == ["tandoor", "test"]:
                    return CompletedProcess(args, 0, json.dumps(host_fixture(cwd.parent / "reference", cwd)))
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
            with self.assertRaisesRegex(homesafe.Blocked, "check: tandoor.lock changed"):
                homesafe.gate(self.root, self.root / "w2", "debug", None, True)

        with patch.object(homesafe.subprocess, "run", side_effect=make_fake(mutate_in="build")), \
                patch.object(homesafe, "compare"):
            with self.assertRaisesRegex(homesafe.Blocked, "build: tandoor.lock changed"):
                homesafe.gate(self.root, self.root / "w3", "debug", None, False)

        with patch.object(homesafe.subprocess, "run", side_effect=make_fake(mutate_in="test")), \
                patch.object(homesafe, "compare"):
            with self.assertRaisesRegex(homesafe.Blocked, "test: tandoor.lock changed"):
                homesafe.gate(self.root, self.root / "w4", "debug", None, False)

        def mutate_lock(reference, project, *args):
            (project / "tandoor.lock").write_text("v2")

        with patch.object(homesafe.subprocess, "run", side_effect=make_fake()), \
                patch.object(homesafe, "compare"), \
                patch.dict("sys.modules", homesafe_lint=SimpleNamespace(check_lint=mutate_lock)):
            with self.assertRaisesRegex(homesafe.Blocked, "lint: tandoor.lock changed"):
                homesafe.gate(self.root, self.root / "w5", "debug", None, False, lint=True)

    def test_lint_requires_debug_comparison(self):
        with patch("sys.argv", ["homesafe.py", str(self.root), "--lint", "--import-only"]), \
                patch("sys.stderr"), self.assertRaises(SystemExit) as error:
            homesafe.main()
        self.assertEqual(error.exception.code, 2)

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
            with self.assertRaisesRegex(homesafe.Blocked, r"DEX classes differ \(only_gradle=1 only_tandoor=1\)"):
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
