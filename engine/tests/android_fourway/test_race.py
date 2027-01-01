"""The race's own logic. python3 -B -m unittest discover -s engine/tests/android_fourway"""
import json
from pathlib import Path
import struct
import sys
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixture  # noqa: E402
import race  # noqa: E402


def dex(strings, calls):
    """The smallest dex file with these strings and (class, method, parameters) references."""
    strings = sorted({*strings, *(s for owner, name, params in calls for s in (owner, name, *params))})
    types = sorted({t for owner, _, params in calls for t in (owner, *params)})
    size = 0x70 + 4 * len(strings) + 4 * len(types) + 12 * len(calls) + 8 * len(calls)
    data, where = b"", []
    for s in strings:
        where.append(size + len(data))
        data += bytes([len(s)]) + s.encode() + b"\0"
    lists = []
    for _, _, params in calls:
        data += b"\0" * (-(size + len(data)) % 4)
        lists.append(size + len(data) if params else 0)
        data += struct.pack(f"<I{len(params)}H", len(params), *(types.index(p) for p in params)) if params else b""
    head, at = bytearray(0x70), 0x70
    for field, count, each in ((0x38, len(strings), 4), (0x40, len(types), 4), (0x48, len(calls), 12), (0x58, len(calls), 8)):
        struct.pack_into("<II", head, field, count, at)
        at += count * each
    return (bytes(head) + b"".join(struct.pack("<I", n) for n in where) + b"".join(struct.pack("<I", strings.index(t)) for t in types)
            + b"".join(struct.pack("<III", 0, 0, n) for n in lists)
            + b"".join(struct.pack("<HHI", types.index(owner), n, strings.index(name)) for n, (owner, name, _) in enumerate(calls)) + data)


class Checks(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.state = {"app-string": 3, "middle-string": 0, "low-string": 0, "compose-string": 0, "resource-value": 1, "new-resource": 2, "manifest": 0}

    def apk(self, state=None, callers=("Ljava/lang/Long;",) * 3, extra=()):
        state = state or self.state
        calls = [(f"Lrace/{m}/MessageKt;", "message", (c,)) for m, c in zip(fixture.LEVELS.values(), callers)]
        with ZipFile(self.root / "a.apk", "w") as z:
            z.writestr("classes.dex", dex([fixture.marker(j, state[j]) for j in state if j.endswith("-string")], calls))
            for n, more in enumerate(extra, 2):
                z.writestr(f"classes{n}.dex", more)
            z.writestr("resources.arsc", fixture.marker("resource-value", state["resource-value"]) + fixture.marker("new-resource", state["new-resource"]))
            z.writestr("AndroidManifest.xml", fixture.marker("manifest", state["manifest"]).encode("utf-16le"))
        return self.root / "a.apk"

    def check(self, apk):
        race.check_apk(apk, self.state, dict.fromkeys(fixture.LEVELS, 1))

    def test_apk(self):
        self.check(self.apk())
        for job in self.state:
            with self.subTest(job), self.assertRaises(race.Wrong):
                self.check(self.apk(dict(self.state, **{job: 9})))

    def test_a_stale_copy_or_caller_in_a_second_dex_fails(self):
        for more in (dex([fixture.marker("app-string", 2)], []), dex([], [("Lrace/core0/MessageKt;", "message$default", ("Ljava/lang/Integer;",))])):
            with self.assertRaises(race.Wrong):
                self.check(self.apk(extra=[more]))

    def test_report(self):
        path = self.root / "TEST-a.xml"
        good = '<testsuite><testcase classname="race.core1.CheckedTest" name="revision4"/></testsuite>'
        path.write_text(good)
        race.check_test(self.root, "", 4)
        for text, revision in ((good, 5), (good.replace("/></", "><failure/></testcase></"), 4), (good.replace("<testcase", '<testcase name="x"/><testcase'), 4)):
            path.write_text(text)
            with self.subTest(text), self.assertRaises(race.Wrong):
                race.check_test(self.root, "", revision)


class Harness(unittest.TestCase):
    def test_every_tool_leads(self):
        tools = ["a", "b", "c", "d"]
        self.assertEqual({race.order(tools, n)[0] for n in range(4)}, set(tools))
        self.assertEqual({race.order(tools, n)[-1] for n in range(4, 8)}, set(tools))

    def test_losses_come_first_and_gaps_are_named(self):
        rounds = [{"tandoor": {"undo": {"seconds": 1}, "test": {"seconds": 3}, "manifest": {"seconds": 1}},
                   "gradle": {"undo": {"seconds": 2}, "test": {"seconds": 2}}}]
        lines = race.table(race.medians(rounds, ["tandoor", "gradle"]), ["tandoor", "gradle"]).splitlines()[2:]
        self.assertIn("| Test | 3.000 | 2.000 | 1.50 **loss** |", lines[0])
        self.assertIn("| Undo | 1.000 | 2.000 | 0.50 |", lines[1])
        self.assertIn("not supported", lines[2])


class Sources(unittest.TestCase):
    def test_shape_and_edits(self):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            fixture.generate(root)
            self.assertEqual((len(fixture.MODULES), len(list(root.rglob("*.kt")))), (45, 406))
            self.assertEqual(json.loads((root / "fixture.json").read_text())["kotlin"], fixture.KOTLIN)
            edits = fixture.Edits(root)
            for job in fixture.EDITS:
                before = {p: p.read_bytes() for p in root.rglob("*") if p.is_file()}
                edits.change(job, 1)
                after = {p: p.read_bytes() for p in root.rglob("*") if p.is_file()}
                self.assertEqual(sum(before.get(p) != data for p, data in after.items()), 2 if job == "test" else 1, job)

    def test_library_graph(self):
        rows = fixture.read_lock(fixture.HERE / "tandoor.lock")
        ids = {r["id"] for r in rows}
        self.assertEqual(len({i.rsplit(":", 1)[0] for i in ids}), len(rows))
        self.assertTrue(all(d in ids for r in rows for d in r["deps"]))
        fixture.library_ids(fixture.LIBRARIES, rows)


if __name__ == "__main__":
    unittest.main()
