from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from homesafe_clean import keep_libraries, restored_table, small_table, table


class CleanTest(unittest.TestCase):
    def test_only_converted_libraries_are_shared(self):
        with TemporaryDirectory() as directory:
            actions, to = Path(directory) / "actions", Path(directory) / "to"
            with self.assertRaises(ValueError):
                keep_libraries(actions, to)
            for i, kind in enumerate(["librarydex", "kotlin", "synthetics"]):
                blob = str(i) * 64
                for name, text in ((f"ac/{i}{i}/{i}key", f"sum\n{kind} {blob} 4\n{{}}\n"), (f"cas/{blob[:2]}/{blob}", kind)):
                    (actions / name).parent.mkdir(parents=True)
                    (actions / name).write_text(text)
            self.assertEqual(keep_libraries(actions, to), 2)
            self.assertEqual({p.read_text() for p in (to / "cas").glob("*/*")}, {"librarydex", "synthetics"})
            self.assertEqual({p.name for p in (to / "ac").glob("*/*")}, {"0key", "2key"})

    def test_changes_are_medians_of_pairs(self):
        row = lambda name, seconds: dict(setting=name, seconds=seconds, cpu_seconds=1, peak_kib=2048, least_free_mib=5)
        rows = [row("downloads", 9)]
        for base, harness, shared in ((100, 90, 50), (200, 190, 100), (100, 80, 60)):
            rows += [row("baseline", base), row("harness", harness), row("shared", shared)]
        lines = table(rows).splitlines()
        self.assertIn("|harness|90 / 190 / 80|-10.0%|", lines[4])
        self.assertIn("|shared|50 / 100 / 60|-50.0%|", lines[5])
        with self.assertRaises(ValueError):
            table(rows[:-1])

    def test_restored_builds_are_paired(self):
        rows = [dict(setting=n, seconds=s, restored=r, steps=[1, 2, 3]) for n, s, r in (("baseline", 40, 1), ("harness", 10, 3), ("harness", 12, 3), ("baseline", 40, 1))]
        self.assertEqual(restored_table(rows).splitlines()[2:], ["|Baseline|40 / 40||1 of 3|", "|Harness|10 / 12|-72.5%|3 of 3|"])

    def test_edits_are_compared_by_phase(self):
        rows = [dict(phase=p, setting=n, seconds=s) for p, n, s in (
            ("unchanged", "baseline", 2), ("unchanged", "harness", 1), ("core", "harness", 11), ("core", "baseline", 10))]
        self.assertEqual(small_table(rows).splitlines()[2:], ["|unchanged|2|1|-50.0%|", "|core|10|11|+10.0%|"])


if __name__ == "__main__":
    unittest.main()
