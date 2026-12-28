#!/usr/bin/env python3
"""Lightweight structural and contract tests for engine/import/model.init.gradle."""
import glob
import os
import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MODEL_INIT = ROOT / "engine" / "import" / "model.init.gradle"
CONVERT_RS = ROOT / "engine" / "crates" / "xdl" / "src" / "convert.rs"
GAPS_RS = ROOT / "engine" / "crates" / "tandoor" / "src" / "gaps.rs"


class ModelInitContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.script = MODEL_INIT.read_text(encoding="utf-8")
        cls.convert_rs = CONVERT_RS.read_text(encoding="utf-8")
        cls.gaps_rs = GAPS_RS.read_text(encoding="utf-8")

    def test_groovy_syntax_parses_when_groovy_jar_available(self):
        jars = sorted(
            glob.glob(os.path.expanduser("~/.gradle/wrapper/dists/**/groovy-[34].*.jar"), recursive=True)
        )
        if not jars:
            self.skipTest("No cached Gradle Groovy JAR available")
        cmd = [
            "java",
            "-cp",
            jars[0],
            "groovy.lang.GroovyShell",
            "-e",
            (
                'def cfg = org.codehaus.groovy.control.CompilerConfiguration.DEFAULT;'
                'def su = new org.codehaus.groovy.control.SourceUnit('
                '"model.init.gradle", '
                f'new org.codehaus.groovy.control.io.FileReaderSource(new File("{MODEL_INIT}"), cfg), '
                'cfg, null, new org.codehaus.groovy.control.ErrorCollector(cfg));'
                'su.parse();'
            ),
        ]
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
        self.assertEqual(res.returncode, 0, f"Groovy parse failed:\n{res.stdout}\n{res.stderr}")

    def test_android_runtime_classpath_kept_private(self):
        self.assertIn("config.runtimeClasspath = androidRt", self.script)
        self.assertNotIn("config.runtimeOnly = (config.runtimeOnly ?: []) + androidRt", self.script)
        self.assertIn('"runtimeClasspath"', self.convert_rs)

    def test_stability_analyzer_trace_all_fails_closed(self):
        self.assertNotIn("ext.traceAll.enabled.getOrElse(false)", self.script)
        self.assertIn("ext.traceAll.enabled.orNull", self.script)
        self.assertIn("traceAllEnabled == Boolean.FALSE", self.script)

    def test_no_broad_compose_or_disabled_task_bypasses(self):
        # Must use explicit allowlist + plugin codeSource check, never a raw prefix return.
        self.assertNotIn('type.startsWith("org.jetbrains.compose.resources.") && dep.project.plugins.hasPlugin', self.script)
        self.assertIn("def composeResourceTasks = [", self.script)
        self.assertIn("fromPlugin(dep, dep.project.plugins.findPlugin(\"org.jetbrains.compose\"))", self.script)
        self.assertIn("fromPlugin(dep, dep.project.plugins.findPlugin(\"androidx.room3\"))", self.script)
        # Disabled legacy ProcessResources bypass must require an enabled replacement task.
        self.assertIn('t.project.tasks.findByName("${tgt.name}ProcessResources")?.enabled == true', self.script)

    def test_compose_resources_112_and_never_verification(self):
        self.assertIn("org.jetbrains.compose.components:components-resources:1.12.0", self.script)
        self.assertIn("org.jetbrains.compose.components:components-resources:1.13.0", self.script)
        self.assertIn("kmp.composeResourcesDisabled = [:]", self.script)
        self.assertIn("hasGenKotlinDirs", self.script)
        # Must not rely on realizing all tasks via p.tasks.findAll for disabled mode.
        compose_block = self.script.split("def composeResources = {")[1].split("def composeDesktopApp = {")[0]
        self.assertNotIn("p.tasks.findAll", compose_block)

    def test_desktop_application_fields_match_convert_rs(self):
        desktop_block = self.script.split("def composeDesktopApp = {")[1].split("def describe = {")[0]
        for field in (
            "mainClass",
            "jvmArgs",
            "packageName",
            "packageVersion",
            "description",
            "vendor",
            "appResourcesRootDir",
            "modules",
            "bundleID",
            "dockName",
            "appCategory",
            "minimumSystemVersion",
            "iconFile",
            "infoPlistExtraXml",
            "nativeHelpers",
            "composeResourcesUnused",
        ):
            self.assertIn(field, desktop_block, f"missing {field} in composeDesktopApp")
        self.assertIn('if (m.desktopApplication) m.desktopApplication.plugin = attempt { fingerprint(proj, "org.jetbrains.compose") }', self.script)
        # NativeHelper kind must use "dylib" (matching tandoor.xdls / project.rs), not "library".
        self.assertIn('kind = "dylib"', desktop_block)

    def test_hot_reload_evidence_pins_120_hash_and_checks_dev_configs(self):
        hr_hash = "b9555001f2dc3a0ba579a9b4cd2043e1e40f474afdb598f542b538c74be26f23"
        self.assertIn(hr_hash, self.script)
        self.assertIn(hr_hash, self.gaps_rs)
        self.assertIn("allowedDevDep", self.script)
        self.assertIn("devSetsOk", self.script)
        self.assertIn("composeHotReloadMcp", self.script)
        self.assertIn("composeHotReloadRuntime", self.script)

    def test_kmp_native_test_modules_and_suites_extracted(self):
        self.assertIn("cfg.testModules", self.script)
        self.assertIn("cfg.testSuites", self.script)
        self.assertIn("run.executionTask.get()", self.script)
        # Ensure Rust consumers read the exact same field names.
        self.assertIn('list(cfg, "testModules")', self.convert_rs)
        self.assertIn('cfg["testSuites"]', self.convert_rs)


if __name__ == "__main__":
    unittest.main()
