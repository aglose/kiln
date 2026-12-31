"""Test profile isolation and parity failures without Gradle or the Android SDK."""
from contextlib import contextmanager
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile, ZipInfo

import duckduckgo_profile as profile


class Profile(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name) / "project"
        self.root.mkdir()
        (self.root / "tandoor.lock").write_bytes(b"pinned")
        self.files = {}
        for module, (path, before, _) in profile.EDITS.items():
            source = self.root / path
            source.parent.mkdir(parents=True)
            source.write_text(before)
            self.files[module] = source

    def test_counts_only_the_server_and_its_descendants(self):
        rows = "  3  2 20\n  1 0 500\n  2 1 80\n  4 1 600\n  5 3 70\n"
        self.assertEqual(profile.tree_rss(2, rows), 170)

    def test_ksp_check_rejects_local_and_downstream_steps(self):
        imports = dict(label="edit wildcard", compilers={":duckchat-impl ksp": {}})
        for case in [*profile.EDITS, "app again", "warning", "alias"]:
            module = case if case in profile.EDITS else "app"
            row = dict(label=f"edit {case}", compilers={f":{module} kotlin": {}})
            profile.check_ksp_reuse([imports, row])
            row["compilers"][f":{module} ksp"] = {"restored": True}
            with self.assertRaisesRegex(AssertionError, f":{module} ksp"):
                profile.check_ksp_reuse([row])
        downstream = dict(label="edit duckchat-impl", compilers={":app ksp": {}})
        with self.assertRaisesRegex(AssertionError, ":app ksp"):
            profile.check_ksp_reuse([downstream])
        downstream["label"] = "edit common-utils"
        with self.assertRaisesRegex(AssertionError, ":app ksp"):
            profile.check_ksp_reuse([downstream])
        with self.assertRaisesRegex(AssertionError, "needs at least one"):
            profile.check_ksp_reuse([imports])

    def test_reports_restores_separately_from_skipped_steps(self):
        output = io.StringIO()
        profile.summary([dict(label="undo app", seconds=2, peak_rss_kib=2048, ran=3,
                              compilers={":app kotlin": dict(restored=True, seconds=0.15)})], output)
        self.assertIn("| undo app | 2.000 | 2.0 | 3 | 0.150 restored | skipped | 0 | 0 |", output.getvalue())

    def test_reports_ksp_steps_and_metro_retries_across_modules(self):
        output = io.StringIO()
        profile.summary([dict(label="edit", seconds=2, peak_rss_kib=2048, ran=4, compilers={
            ":lib ksp": {}, ":other ksp": {"restored": True},
            ":lib kotlin": {"why": "changed: File.kt, full compilation after Metro lookup check"},
            ":other kotlin": {"why": "full compilation for generated Kotlin delegation"},
        })], output)
        self.assertIn("| skipped | skipped | 2 | 1 |", output.getvalue())

    def test_refuses_ambiguous_edits_and_restores_failed_edits(self):
        source = self.files["app"]
        before = source.read_bytes()
        with self.assertRaises(RuntimeError), profile.edited(self.root, "app"):
            self.assertNotEqual(source.read_bytes(), before)
            raise RuntimeError("build failed")
        self.assertEqual(source.read_bytes(), before)
        source.write_bytes(before * 2)
        with self.assertRaises(ValueError), profile.edited(self.root, "app"):
            self.fail("ambiguous edit")

    def apk(self, entries, signature=b"", comment=b""):
        path = self.root / "app.apk"
        with ZipFile(path, "w") as archive:
            for name, contents, method in entries:
                archive.writestr(ZipInfo(name), contents, compress_type=method)
            archive.comment = comment
        if signature:
            # Put a small synthetic APK signing block before the central directory.
            raw = path.read_bytes()
            pointer = raw.rindex(b"PK\x05\x06") + 16
            offset = int.from_bytes(raw[pointer:pointer + 4], "little")
            size = (len(signature) + 24).to_bytes(8, "little")
            block = size + signature + size + b"APK Sig Block 42"
            path.write_bytes(raw[:offset] + block + raw[offset:pointer] +
                             (offset + len(block)).to_bytes(4, "little") + raw[pointer + 4:])
        return dict(label="sample", sha256=profile.sha256(path), _steps=[":duckchat-impl kotlin", ":app apk"],
                    _layout=profile.apk_layout(path))

    def test_reports_content_order_and_packing_without_exposing_contents(self):
        first = self.apk([("classes.dex", b"secret one", ZIP_STORED), ("a", b"secret two", ZIP_STORED),
                          ("gone", b"", ZIP_STORED)])
        second = self.apk([("a", b"secret two", ZIP_DEFLATED), ("classes.dex", b"secret three", ZIP_STORED),
                           ("new", b"", ZIP_STORED)])
        with self.assertRaises(AssertionError) as error:
            profile.require_same_apk(first, second)
        text = str(error.exception)
        for item in ("content CRC/size", "entry order", "packing", "classes.dex", "missing", "gone",
                     "added", "new", ":duckchat-impl kotlin", ":app apk"):
            self.assertIn(item, text)
        self.assertNotIn("secret", text)

    def test_rejects_even_signature_only_or_trailer_only_differences(self):
        entries = [("classes.dex", b"same", ZIP_STORED)]
        first = self.apk(entries, signature=b"initial")
        profile.require_same_apk(first, self.apk(entries, signature=b"initial"))
        with self.assertRaisesRegex(AssertionError, "APK signing block differs"):
            profile.require_same_apk(first, self.apk(entries, signature=b"changed"))
        with self.assertRaisesRegex(AssertionError, "trailer"):
            profile.require_same_apk(first, self.apk(entries, signature=b"initial", comment=b"comment"))

    def simulate(self, wrong=None, fallback=False):
        outputs = []

        @contextmanager
        def server(root, out):
            outputs.append(Path(out))
            yield out

        def measure(root, session, label, *, offline=True):
            self.assertEqual(offline, label != "initial")
            active = [m for m, f in self.files.items() if f.read_text() == profile.EDITS[m][2]]
            expected = [label.split()[1]] if label.startswith(("clean ", "edit ")) else []
            self.assertEqual(active, expected)
            digest = "wrong" if wrong == label else ",".join(active) or "base"
            compiled = self.files if label == "initial" else active
            return dict(label=label, sha256=digest, ran=int(label != "unchanged"), _layout=({}, None), _steps=[],
                        compilers={f":{m} kotlin": {"delegation_fallback": fallback or m == "duckchat-impl"}
                                   for m in compiled})

        with patch.object(profile, "server", server), patch.object(profile, "measure", measure):
            result = profile.profile(self.root, list(self.files))
        self.assertEqual(len(set(outputs)), 1 + len(self.files))
        self.assertEqual(len(result), 2 + 3 * len(self.files))
        self.assertFalse(any("_layout" in row or "_steps" in row for row in result))

    def test_edits_are_isolated_and_clean_builds_get_fresh_output_trees(self):
        self.simulate()

    def test_metro_undo_and_combined_clean_reference(self):
        for _, edits in profile.EXTRA.values():
            for path, before, _ in edits:
                file = self.root / path
                file.parent.mkdir(parents=True, exist_ok=True)
                if not file.exists() or before not in file.read_text():
                    with file.open("a") as out:
                        out.write(before + "\n")
        original = {p: p.read_bytes() for p in self.root.rglob("*.kt")}
        outputs = []

        @contextmanager
        def server(root, out):
            outputs.append(out)
            yield out

        def measure(root, session, label, **kwargs):
            state = [p.read_bytes() for p in original]
            if label.startswith("undo "):
                self.assertEqual(state, list(original.values()))
            if label in ("edit combined", "clean combined"):
                for key in ["warning", "alias", "wildcard"]:
                    for path, _, after in profile.EXTRA[key][1]:
                        self.assertIn(after, (root / path).read_text())
            if label in ("edit alias", "edit wildcard"):
                state = list(original.values())  # imports need not change bytecode
            return dict(label=label, sha256=state, ran=int(label != "unchanged"), _steps=[],
                        compilers={f":{m} kotlin": {} for m in self.files})

        with patch.object(profile, "server", server), patch.object(profile, "measure", measure):
            samples = profile.profile(self.root, list(self.files), metro=True)
        self.assertEqual(len(set(outputs)), 2)
        self.assertEqual(len(samples), 3 + 2 * len(profile.METRO_EDITS))
        self.assertEqual(samples[-1]["label"], "clean combined")
        self.assertEqual(original, {p: p.read_bytes() for p in original})

    def test_rejects_unnecessary_app_fallback(self):
        with self.assertRaisesRegex(AssertionError, "external delegates"):
            self.simulate(fallback=True)

    def test_rejects_noop_undo_and_clean_mismatches(self):
        for wrong in ("unchanged", "undo app", "clean duckchat-impl"):
            with self.subTest(wrong=wrong), self.assertRaisesRegex(AssertionError, "APK mismatch"):
                self.simulate(wrong)
