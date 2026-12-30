import unittest

from homesafe_tune import SETTINGS, kinds, rotate


class TuneTest(unittest.TestCase):
    def test_every_shard_runs_all_settings_from_another_start(self):
        orders = [rotate(SETTINGS, i) for i in range(4)]
        self.assertEqual({o[0] for o in orders}, set(SETTINGS))
        for order in orders:
            self.assertEqual(set(order), set(SETTINGS))

    def test_steps_group_by_kind_without_module_names(self):
        steps = [dict(step=":private:a kotlin", seconds=1), dict(step=":b kotlin", seconds=2.5), dict(step=":b shrink", seconds=9)]
        self.assertEqual(kinds(dict(steps=steps)), {"shrink": 9, "kotlin": 3.5})


if __name__ == "__main__":
    unittest.main()
