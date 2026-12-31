from contextlib import ExitStack
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from zipfile import ZipFile, ZipInfo

import duckduckgo_fresh as race


class FreshComparison(unittest.TestCase):
    def test_deployment_pins_digest_and_scopes_credentials(self):
        with TemporaryDirectory() as tmp, patch.object(race.subprocess, "run") as run:
            binary = Path(tmp) / "tandoor"
            with patch.object(race.ci, "sha", return_value="other"), self.assertRaisesRegex(ValueError, "Wrong engine"):
                race.install_engine(binary, {"HOME": tmp}, "fixture")
            args = run.call_args.args[0]
            self.assertEqual(args[2:], [race.ENGINE, "--sha256", race.DIGEST, "--to", binary])
            self.assertEqual(args[1].name, "install_prebuilt.py")
            self.assertEqual(run.call_args.kwargs["env"]["GH_TOKEN"], "fixture")
            self.assertTrue(run.call_args.kwargs["check"])
            binary.touch()
            with self.assertRaisesRegex(ValueError, "already installed"):
                race.install_engine(binary, {}, "fixture")

    def test_never_removes_unknown_sdk_directories(self):
        with TemporaryDirectory() as tmp:
            sdk = Path(tmp)
            kept = sdk / "ndk/28.2.13676358"
            kept.mkdir(parents=True)
            before = race.sdk_packages(sdk)
            new = sdk / "cmake/3.22.1"
            new.mkdir(parents=True)
            race.reset_sdk(sdk, before)
            self.assertFalse(new.exists())
            self.assertTrue(kept.exists())
            extra = sdk / "ndk/unknown"
            extra.mkdir()
            with self.assertRaisesRegex(ValueError, "Unexpected SDK"):
                race.reset_sdk(sdk, before)
            self.assertTrue(extra.exists())

    def test_rejects_missing_downloads_and_gradle_fallback(self):
        with TemporaryDirectory() as tmp:
            state = Path(tmp)
            for tool in ("gradle", "tandoor"):
                with self.assertRaisesRegex(ValueError, "dependency downloads"):
                    race.downloads(tool, state)
            (state / "gradle/caches").mkdir(parents=True)
            with self.assertRaisesRegex(ValueError, "Gradle's cache"):
                race.downloads("tandoor", state)

    def exercise(self, problem=None):
        with TemporaryDirectory() as tmp, ExitStack() as stack:
            root = Path(tmp).resolve()
            sdk = root / "sdk"
            (sdk / "platforms/android-36").mkdir(parents=True)
            ndk = sdk / "ndk/30.0.16248370"
            (root / "migrated").mkdir()
            (root / "migrated/tandoor.lock").write_text("locked")
            (root / "original").mkdir()
            (root / "debug.keystore").write_text("same identity")
            report = root / "report.json"
            stack.enter_context(patch.dict(os.environ, ANDROID_HOME=str(sdk), JAVA_HOME="/jdk",
                                          GRADLE_USER_HOME="/import/gradle", TANDOOR_STORE="/import/store",
                                          TANDOOR_OUT="/inherited", GITHUB_STEP_SUMMARY=str(root / "summary"),
                                          GITHUB_SHA="harness"))
            now = 0
            sequence = []

            def install_sdk(env):
                nonlocal now
                self.assertNotIn("GH_TOKEN", env)
                self.assertFalse(ndk.exists())
                ndk.mkdir(parents=True)
                now += 17

            def install_engine(binary, env, token):
                nonlocal now
                self.assertEqual(token, "fixture")
                self.assertFalse(binary.exists())
                binary.parent.mkdir()
                binary.touch()
                now += 7

            def build(project, env, args):
                nonlocal now
                self.assertNotIn("GH_TOKEN", env)
                self.assertNotIn("TANDOOR_OUT", env)
                gradle, store = Path(env["GRADLE_USER_HOME"]), Path(env["TANDOOR_STORE"])
                self.assertTrue(gradle.is_relative_to(root))
                self.assertTrue(store.is_relative_to(root))
                self.assertTrue(ndk.is_dir())
                self.assertEqual((Path(env["ANDROID_USER_HOME"]) / "debug.keystore").read_text(), "same identity")
                self.assertEqual(env["JAVA_TOOL_OPTIONS"], "-Duser.home=" + env["HOME"])
                self.assertFalse(gradle.exists())
                is_gradle = args[0] == "./gradlew"
                self.assertEqual(Path(env["HOME"]), root / ("gradle" if is_gradle else "tandoor") / "home")
                offline = "--offline" in args
                if offline:
                    self.assertFalse(is_gradle)
                    self.assertTrue((store / "files").is_symlink())
                    self.assertFalse((store / "dex").exists())
                    self.assertEqual(Path(env["PATH"].split(":")[0]) / "tandoor", root / "tandoor/bin/tandoor")
                    sequence.append("replay")
                else:
                    self.assertFalse(store.exists())
                    sequence.append("gradle" if is_gradle else "tandoor")
                if is_gradle:
                    self.assertIn("--no-build-cache", args)
                    self.assertIn("-Dorg.gradle.jvmargs=" + race.cold.SETTINGS["C1"], args)
                    self.assertFalse((root / "gradle/bin/tandoor").exists())
                    file = gradle / "caches/modules-2/files-2.1/g/a/v/key/lib.jar"
                    apk = project / "app/build/outputs/apk/playDebug/app.apk"
                    apk.parent.mkdir(parents=True)
                    stdout = "> Task :app:assemblePlayDebug"
                    elapsed = 100
                else:
                    if not offline:
                        self.assertEqual(args[0], str(root / "tandoor/bin/tandoor"))
                        self.assertTrue(Path(args[0]).is_file())
                    self.assertIn("--locked", args)
                    self.assertEqual(env["TANDOOR_STRICT_IMPORT"], "1")
                    self.assertEqual(env["TANDOOR_CACHE"], "off")
                    file = store / "files/key/lib.jar"
                    apk = project / "app.apk"
                    (store / "dex/key").mkdir(parents=True)
                    steps = [dict(step=name, start=0, seconds=1, why="first time") for name in ("lib dex", ":app apk")]
                    warnings = [] if offline and problem == "warning" else [{"message": str(store / "files/key/lib.jar")}]
                    stdout = json.dumps(dict(ok=True, signed=True, apk=apk.name, steps=steps, warnings=warnings, libraryDexKeys=["key"],
                                             settings=dict(heap="6g", threads=4)))
                    elapsed = 20
                    if problem == "lock":
                        (project / "tandoor.lock").write_text("changed")
                if not offline:
                    file.parent.mkdir(parents=True)
                    file.write_bytes(b"download")
                self.assertEqual(file.read_bytes(), b"download")
                with ZipFile(apk, "w") as z:
                    changed = (problem == "replay" and offline) or (problem == "later" and len(sequence) == 4)
                    z.writestr(ZipInfo("classes.dex"), b"other" if changed else b"same")
                now += elapsed
                return stdout, dict(build=elapsed)

            for obj, name, replacement in [
                    (race, "install_sdk", install_sdk), (race, "install_engine", install_engine),
                    (race.cold, "build", build), (race.time, "monotonic", lambda: now),
                    (race.ddg, "checkout", lambda *_: None), (race, "keystore", lambda *_: None),
                    (race.ci, "prepare", lambda *_: root / "migrated"), (race.ddg, "verify_apk", lambda *_: None),
                    (race.ci, "verify", lambda *_: "same"), (race.ci, "compare", lambda *_: {"differences": []}),
                    (race, "settle", lambda: None), (race.subprocess, "run", lambda *a, **k: None)]:
                stack.enter_context(patch.object(obj, name, replacement))
            stack.enter_context(patch("builtins.print"))
            try:
                race.benchmark(root, root, report, "C1", "fixture")
            finally:
                result = json.loads(report.read_text())
                if problem == "warning":
                    self.assertEqual(len(result["diagnostic_mismatches"]), 2)
                    self.assertFalse(result["build"]["target_met"])
                elif problem:
                    self.assertNotIn("seconds", result)
            self.assertEqual(sequence, ["gradle", "tandoor", "replay", "tandoor", "gradle"])
            self.assertEqual(len(result["comparisons"]), 2)
            self.assertEqual(result["seconds"]["median_seconds"], {"gradle": 117, "tandoor": 44})
            self.assertTrue(result["build"]["target_met"])
            self.assertFalse(result["seconds"]["target_met"])
            self.assertEqual([r["engine"] for r in result["runs"]], [0, 7, 7, 0])
            self.assertNotIn("fixture", report.read_text())

    def test_all_provisioning_is_timed(self):
        self.exercise()

    def test_offline_replay_must_match_diagnostics(self):
        with self.assertRaisesRegex(ValueError, "Diagnostics differ"):
            self.exercise("warning")

    def test_mismatch_or_mutated_lock_prevents_result(self):
        for problem in ("replay", "later", "lock"):
            with self.subTest(problem=problem), self.assertRaisesRegex((AssertionError, ValueError), "APK mismatch|lock"):
                self.exercise(problem)
