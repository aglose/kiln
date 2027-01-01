"""Validate the recorded four-way evidence without a Mac, daemon or network."""
from collections import defaultdict
import json
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
import unittest

from kotlinconf_core import ORIGINAL, REVISION, ZONES
from kotlinconf_fourway.buck import add_kotlin
from kotlinconf_fourway.fixture import JOBS, generate
from kotlinconf_fourway.native import passed
from kotlinconf_jvm import TOOLS as RACERS, fingerprint, losses, order, table, verify

TOOLS = ("tandoor", "gradle", "bazel", "buck2")
PHASES = ("unchanged", "edit", "undo")


class Harness(unittest.TestCase):
    def test_every_tool_takes_every_position(self):
        names = list(RACERS)
        self.assertEqual([set(column) for column in zip(*(order(names, i) for i in range(4)))], [set(names)] * 4)

    def test_every_loss_is_reported_with_the_largest_first(self):
        rows = [("a", "tandoor", 1.0), ("a", "tandoor", 3.0), ("a", "tandoor", 9.0), ("a", "bazel", 2.5), ("b", "tandoor", 1.0),
                ("b", "buck2", 2.0), ("c", "tandoor", 5.0), ("c", "bazel", 4.0), ("c", "buck2", 1.0)]
        medians = table([dict(job=j, tool=t, seconds=s) for j, t, s in rows])
        self.assertEqual(medians["a"], {"tandoor": 3.0, "bazel": 2.5})
        self.assertEqual([(x["job"], x["best"]) for x in losses(medians)], [("c", "buck2"), ("a", "bazel")])

    def test_a_missing_marker_or_class_is_a_failure(self):
        files = {"app0": {"A.class": b"..new.."}}
        verify("body", files, [("app0", "A.class", b"new"), ("not-built", "B.class", b"new")])
        for name, marker in (("A.class", b"old"), ("B.class", b"new")):
            with self.assertRaises(ValueError):
                verify("body", files, [("app0", name, marker)])

    def test_only_named_classes_are_compared_apart(self):
        files = {"core": {"Id.class": b"1", "A.class": b"2"}}
        other = {"core": {"Id.class": b"x", "A.class": b"2"}}
        self.assertEqual(fingerprint(files, {"Id.class"})[0], fingerprint(other, {"Id.class"})[0])
        self.assertNotEqual(fingerprint(files, {"Id.class"})[1], fingerprint(other, {"Id.class"})[1])
        self.assertNotEqual(fingerprint(files, ())[0], fingerprint(other, ())[0])

    def test_failed_and_skipped_tests_do_not_pass(self):
        with TemporaryDirectory() as temp:
            report = Path(temp) / "TEST-a.xml"
            report.write_text('<testsuite><testcase name="revision1"/></testsuite>')
            self.assertEqual(passed(Path(temp)), ["revision1"])
            for tag in ("failure", "error", "skipped"):
                report.write_text(f'<testsuite><testcase name="revision1"><{tag}/></testcase></testsuite>')
                with self.assertRaises(ValueError):
                    passed(Path(temp))

    def test_the_compiler_row_goes_into_the_table_of_the_prelude_once(self):
        text = add_kotlin('_KOTLIN_JARS = {\n    "2.0.0": {},\n}\n')
        self.assertIn('    "2.5.0": {\n        "jvm-abi-gen": _KotlinJar(', text)
        self.assertEqual(add_kotlin(text), text)
        with self.assertRaises(ValueError):
            add_kotlin("_OTHER = {}\n")


class ModulesFixture(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.project, self.edits = generate("modules", self.root)

    def sources(self, root=None):
        root = root or self.root
        return {f.relative_to(root).as_posix(): f.read_bytes() for f in root.rglob("*.kt")}

    def test_same_bytes_every_time_and_the_application_needs_every_module(self):
        with TemporaryDirectory() as temp:
            generate("modules", Path(temp))
            self.assertEqual(self.sources(Path(temp)), self.sources())
        modules = {m.name for m in self.project.modules} - {"prime"}
        self.assertEqual(set(self.project.closure("app0")), modules)
        main = [n for n in self.sources() if "/src/main/" in n and not n.startswith("prime/")]
        self.assertEqual((len(modules), len(main)), (30, 360))
        self.assertEqual(self.project.jobs, JOBS)

    def test_an_edit_changes_its_file_and_undo_and_branch_return_restore_it(self):
        before = self.sources()
        value = self.edits.value
        (module, _, marker), = self.edits.body(7)
        changed = {n for n, data in self.sources().items() if data != before[n]}
        self.assertEqual((changed, marker), ({f"{module}/src/main/kotlin/bench/{module}/Edit.kt"}, b"app0_body_7"))
        self.edits.body(value)
        self.assertEqual(self.sources(), before)
        expected, back = self.edits.branch(8)
        self.assertEqual(len(set(self.sources()) - set(before)), 1)
        self.assertEqual(len(expected), 4)
        back()
        self.assertEqual(self.sources(), before)

    def test_each_signature_is_new_and_names_every_module_that_must_recompile(self):
        markers = {self.edits.signature_low(n)[0][2] for n in range(64)}
        self.assertEqual(len(markers), 64)
        users = {m for m, _, _ in self.edits.signature_low(1)}
        self.assertEqual(users, {m.name for m in self.project.modules if "core0" in m.deps} | {"core0"})


class RecordedRaces(unittest.TestCase):
    def test_every_job_and_round_is_there_with_equal_classes_and_true_medians(self):
        for kind, jobs in (("core", set(JOBS) - {"body-low"}), ("modules", set(JOBS))):
            path = Path(__file__).resolve().parents[1] / f"benchmarks/kotlinconf/jvm-fourway-{kind}.json"
            report, seen = json.loads(path.read_text()), {}
            rounds = range(1, report["rounds"] + 1)
            self.assertEqual({(r["tool"], r["job"], r["round"]) for r in report["samples"]},
                             {(t, j, i) for t in TOOLS for j in jobs for i in rounds})
            self.assertEqual(len(report["samples"]), len(TOOLS) * len(jobs) * report["rounds"])
            for row in report["samples"]:
                self.assertEqual(seen.setdefault((row["job"], row["round"]), row["sha256"]), row["sha256"])
            self.assertEqual(table(report["samples"]), report["median_seconds"])
            self.assertEqual(losses(report["median_seconds"]), report["losses"])


class FourWayReport(unittest.TestCase):
    """The first race of December 2026 with its three jobs and the rules of that time."""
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
