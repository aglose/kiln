import unittest

from homesafe_defaults import changes, check_settings, killed, runs, scoped


class DefaultsTest(unittest.TestCase):
    def test_pairs_alternate_within_and_between_runners(self):
        a, b = "manual", "unset"
        self.assertEqual(runs(0), [a, b, b, a, a, b])
        self.assertEqual(runs(1), [b, a, a, b, b, a])
        self.assertEqual(runs(3), [b, a, a, b])

    def test_changes_compare_the_two_runs_of_a_pair_in_either_order(self):
        rows = [dict(setting=n, seconds=s) for n, s in (("manual", 100), ("unset", 101), ("unset", 90), ("manual", 100))]
        self.assertEqual(changes(rows), [1.0, -10.0])

    def test_a_build_with_other_settings_than_expected_stops_the_run(self):
        chosen = dict(threads=4, heap="6g", threadsFrom="machine", heapFrom="machine")
        check_settings(chosen, "unset", False)
        for wrong in (dict(heap="3g"), dict(threads=2), dict(heapFrom="TANDOOR_HEAP")):
            with self.assertRaises(ValueError):
                check_settings(dict(chosen, **wrong), "unset", False)
        with self.assertRaises(ValueError):
            check_settings(chosen, "manual", False)

    def test_the_scope_passes_on_the_environment_and_counts_kills(self):
        command = scoped(["tandoor", "build"], {"PATH": "/bin"}, "/tmp/events")
        self.assertEqual(command[-2:], ["tandoor", "build"])
        self.assertIn("PATH=/bin", command)
        self.assertIn("MemoryMax=7G", command)
        self.assertEqual(killed("low 0\noom 1\noom_kill 2\n"), 2)


if __name__ == "__main__":
    unittest.main()
