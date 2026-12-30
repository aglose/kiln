import unittest

from homesafe_tune import SETTINGS, kinds, pairs, rotate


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

    def test_steps_group_by_kind_without_module_names(self):
        steps = [dict(step=":private:a kotlin", seconds=1), dict(step=":b kotlin", seconds=2.5), dict(step=":b shrink", seconds=9)]
        self.assertEqual(kinds(dict(steps=steps)), {"shrink": 9, "kotlin": 3.5})


if __name__ == "__main__":
    unittest.main()
