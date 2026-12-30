import unittest

from homesafe_tune import SETTINGS, kinds, paired_changes, pairs, rotate


class TuneTest(unittest.TestCase):
    def test_every_shard_runs_all_settings_from_another_start(self):
        orders = [rotate(SETTINGS, i) for i in range(4)]
        self.assertEqual({o[0] for o in orders}, set(SETTINGS))
        for order in orders:
            self.assertEqual(set(order), set(SETTINGS))

    def test_r8_has_three_alternating_pairs_and_balances_the_first_build(self):
        a, b = "baseline", "harness"
        self.assertEqual(pairs(0), [a, b, b, a, a, b])
        self.assertEqual(pairs(1), [b, a, a, b, b, a])

    def test_r8_changes_compare_adjacent_runs_in_either_order(self):
        rows = [dict(setting=name, seconds=s, steps={"shrink": r}) for name, s, r in
                zip(pairs(0), [100, 107, 108, 120, 110, 110], [80, 72, 64, 80, 50, 60])]
        self.assertEqual(paired_changes(rows), [dict(wall_pct=7, shrink_pct=-10),
                                                dict(wall_pct=-10, shrink_pct=-20),
                                                dict(wall_pct=0, shrink_pct=20)])
        with self.assertRaises(ValueError):
            paired_changes(rows[:4])

    def test_steps_group_by_kind_without_module_names(self):
        steps = [dict(step=":private:a kotlin", seconds=1), dict(step=":b kotlin", seconds=2.5), dict(step=":b shrink", seconds=9)]
        self.assertEqual(kinds(dict(steps=steps)), {"shrink": 9, "kotlin": 3.5})


if __name__ == "__main__":
    unittest.main()
