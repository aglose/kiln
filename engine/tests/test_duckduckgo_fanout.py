import copy
import io
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from contextlib import contextmanager

import duckduckgo_fanout as bench


class Fanout(unittest.TestCase):
    def test_report_omits_paths_and_unmeasured_steps(self):
        report = {"modules": {":app": [
            dict(step=":app kotlin", ran=True, fanout={"compiled": 3, "rounds": [1, 3]},
                 lookup_prediction={"directReaders": ["private.kt"], "unknown": []}),
            dict(step=":app ksp", ran=True),
            dict(step=":app javac", ran=False, fanout={})]}}
        self.assertEqual(bench.read_fanout(report), {
            ":app kotlin": dict(compiled=3, rounds=[1, 3], directReaders=1, unknownReaders=0)})

    def test_differences_and_missing_evidence_fail(self):
        row = dict(label="app-signature", sha256="hash", lookups={"app": "lookup"},
                   fanout={":app kotlin": {"compiled": 2}})
        for key, value in (("label", "edit app"), ("sha256", "other"), ("lookups", {}), ("fanout", {})):
            with self.subTest(key=key), self.assertRaises(AssertionError):
                bench.compare({"baseline": [row] * 3, "candidate": [row, row, dict(row, **{key: value})]})

    def test_sums_file_counts_not_round_sizes_and_marks_incomplete_results(self):
        stats = dict(requested=1, compiled=2, rounds=[1, 2], mode="incremental")
        a = dict(label="app-signature", seconds=3, fanout={"a": stats, "b": stats})
        b = copy.deepcopy(a)
        b["fanout"]["a"]["mode"] = "retry"
        output = io.StringIO()
        bench.summary({"baseline": [a]*3, "candidate": [b]*3}, output)
        self.assertIn("2 → – | 4 → – | 4 → –", output.getvalue())
        single = dict(label="edit", seconds=1, fanout={"one": dict(requested=1, compiled=1, mode="isolated")})
        output = io.StringIO()
        bench.summary({"baseline": [a]*3, "candidate": [single]*3}, output)
        self.assertIn("2 → 1 | 4 → 1 | 4 → –", output.getvalue())

    def test_sequence_resets_signatures_and_keeps_each_body_isolated(self):
        with TemporaryDirectory() as tmp:
            out = Path(tmp) / "fresh"
            state = {}

            class Edits:
                def change(self, case, rev):
                    state[case] = rev

            @contextmanager
            def engine(*args):
                out.mkdir()
                self.assertEqual(list(state.values()), [0, 0, 0])
                yield None

            @contextmanager
            def edited(root, case):
                self.assertNotIn("body", state)
                state["body"] = case
                yield {":app kotlin"}
                del state["body"]

            def sample(root, session, label, offline=True):
                return dict(label=label, sha256=str(state), lookups={}, ran=int(label != "unchanged"),
                            compilers={f":{m} kotlin": {} for m in bench.EDITS},
                            fanout={":app kotlin": {"compiled": 2}})

            with patch.object(bench, "engine", engine), patch.object(bench, "edited", edited), \
                    patch.object(bench, "sample", sample):
                arms = {name: bench.run_arm(None, out, None, Edits()) for name in ["baseline", "candidate"]}
            bench.compare(arms)
            self.assertEqual(list(state.values()), [1, 1, 1])
            self.assertFalse(out.exists())
