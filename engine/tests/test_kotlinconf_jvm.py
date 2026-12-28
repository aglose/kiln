"""Validate the recorded four-way evidence without a Mac, daemon or network."""
from collections import defaultdict
import json
from pathlib import Path
from statistics import median
import unittest

from kotlinconf_jvm import ORIGINAL, PHASES, REVISION, TOOLS, ZONES


class FourWayReport(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        path = Path(__file__).resolve().parents[1] / "benchmarks/kotlinconf/jvm-fourway.json"
        cls.report = json.loads(path.read_text())
        # The recorded trial used the original executable name. Keep raw evidence intact.
        if "kiln" in cls.report["baseline"]:
            for field in ("baseline", "median_seconds"):
                table = cls.report[field]
                if "tandoor" in table:
                    raise ValueError("ambiguous benchmark tool names")
                table["tandoor"] = table.pop("kiln")
            for sample in cls.report["samples"]:
                if sample["tool"] == "kiln":
                    sample["tool"] = "tandoor"

    def test_inventory_and_restoration(self):
        report = self.report
        self.assertEqual(report["revision"], REVISION)
        self.assertEqual(report["class_count"], 78)
        self.assertEqual(set(report["baseline"]), set(TOOLS))
        hashes = set(report["baseline"].values())
        self.assertEqual(len(hashes), 1)
        seen = {ORIGINAL.decode(): hashes.pop()}
        for row in report["samples"]:
            zone = ZONES[row["round"] - 1] if row["phase"] == "edit" else ORIGINAL
            self.assertEqual(row["zone"], zone.decode())
            self.assertEqual(seen.setdefault(row["zone"], row["classes_sha256"]), row["classes_sha256"])
        self.assertEqual(len(set(seen.values())), report["rounds"] + 1)

    def test_rotating_order_and_medians(self):
        report = self.report
        self.assertEqual(report["rounds"] % len(TOOLS), 0)
        expected = []
        for index in range(report["rounds"]):
            offset = index % len(TOOLS)
            for name in TOOLS[offset:] + TOOLS[:offset]:
                expected.extend((index + 1, name, phase) for phase in PHASES)
        self.assertEqual([(r["round"], r["tool"], r["phase"]) for r in report["samples"]], expected)
        values = defaultdict(list)
        for row in report["samples"]:
            self.assertGreater(row["seconds"], 0)
            values[row["tool"], row["phase"]].append(row["seconds"])
        for (name, phase), samples in values.items():
            self.assertEqual(median(samples), report["median_seconds"][name][phase])
