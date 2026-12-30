import unittest
from unittest.mock import patch

from homesafe_bench import main, order, summarize


class HostedBenchmark(unittest.TestCase):
    def test_off_runner_never_builds(self):
        with patch.dict("os.environ", {}, clear=True), patch("homesafe_bench.measure") as measure:
            with self.assertRaises(ValueError):
                main("debug")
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
