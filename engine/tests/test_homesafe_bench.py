import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from homesafe_bench import add_probe, apk, build_commands, main, order, summarize
from homesafe_benchmark import VARIANT, prepare_locked


class HostedBenchmark(unittest.TestCase):
    def test_off_runner_never_builds(self):
        with patch.dict("os.environ", {}, clear=True), patch("homesafe_bench.measure") as measure:
            for suite in ("debug", "optimized", "lint"):
                with self.assertRaises(ValueError):
                    main(suite)
            measure.assert_not_called()

    def test_alternate_and_keep_phases_separate(self):
        names = ["gradle", "tandoor"]
        self.assertEqual(order(names, 0) + order(names, 1), ["gradle", "tandoor", "tandoor", "gradle"])
        rows = [dict(phase=phase, tool=name, seconds=seconds * scale, peak_kib=kib)
                for phase, scale in [("cold", 10), ("warm", 1)]
                for name, seconds, kib in [("gradle", 3, 40), ("tandoor", 2, 55),
                                           ("tandoor", 4, 60), ("gradle", 5, 50)]]
        result = summarize(rows, names)
        self.assertEqual(result["cold"]["gradle"]["seconds"], 40)
        self.assertEqual(result["warm"]["tandoor"]["seconds"], 3)
        self.assertEqual(result["warm"]["time_delta_pct"], -25)
        self.assertEqual(result["cold"]["memory_delta_pct"], 20)
        optimized = summarize(rows, names, compare_rss=False)
        self.assertNotIn("memory_delta_pct", optimized["cold"])
        self.assertEqual(optimized["cold"]["time_delta_pct"], -25)

    def test_optimized_commands_keep_the_wrapper_offline_and_kotlin_in_process(self):
        commands = build_commands(Path("/bin"), VARIANT)
        self.assertEqual(list(commands), ["gradle", "tandoor"])
        self.assertTrue({"./gradlew", "--no-daemon", "--no-build-cache", "--max-workers=4", "--offline",
                         "-Pkotlin.compiler.execution.strategy=in-process", ":androidApp:assembleBenchmarkRelease"}
                        <= set(commands["gradle"]))
        jvm, = [x for x in commands["gradle"] if x.startswith("-Dorg.gradle.jvmargs=")]
        self.assertIn("-Xmx6g", jvm)
        self.assertEqual(commands["tandoor"], [Path("/bin/harness"), "build", ":androidApp", "--variant",
                                               "benchmarkRelease", "--once", "--locked", "--offline", "--json"])
        self.assertIn("--max-workers=2", build_commands(Path("/bin"), "debug")["gradle"])

    def test_locked_properties_and_kept_probe_are_exclusive_to_the_disposable_tree(self):
        with TemporaryDirectory() as temp, patch("homesafe_benchmark.prepare", return_value={"FIELD": "fake"}):
            root = Path(temp)
            self.assertEqual(prepare_locked(root), {"FIELD": "fake"})
            self.assertEqual((root / "local.properties").read_text(), "FIELD=fake\n")
            with self.assertRaises(FileExistsError):
                prepare_locked(root)
            sources = root / "androidApp/src/main/kotlin"
            sources.mkdir(parents=True)
            add_probe(root, VARIANT)
            self.assertIn("@androidx.annotation.Keep\nclass BenchProbe", (sources / "BenchProbe.kt").read_text())

    def test_optimized_output_rejects_unsigned_or_debug_substitution(self):
        with TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            path = root / ".tandoor/benchmarkRelease/androidApp/androidApp-benchmarkRelease.apk"
            path.parent.mkdir(parents=True)
            path.touch()
            report = dict(ok=True, signed=True, apk=str(path))
            self.assertEqual(apk(root, "tandoor", json.dumps(report), VARIANT), path)
            for invalid in [dict(report, signed=False), dict(report, apk=str(path).replace(VARIANT, "debug"))]:
                with self.assertRaises(ValueError):
                    apk(root, "tandoor", json.dumps(invalid), VARIANT)
