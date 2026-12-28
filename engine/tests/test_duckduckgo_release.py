"""Exercise release comparison failures without compiling the whole application."""
from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import struct
import subprocess
from tempfile import TemporaryDirectory
import unittest

from unittest.mock import patch
from zipfile import ZipFile

from duckduckgo_release import compare_resources, compare_shrinker, sdk_classpath, sidecars, xml_without_lines


class Shrinker(unittest.TestCase):
    def setUp(self):
        work = TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.gradle = Path(work.name) / "gradle"
        self.app = Path(work.name) / "app"
        self.gradle.mkdir()
        (self.app / "r8").mkdir(parents=True)
        self.mapping = ("com.duckduckgo.app.Main -> a:\n"
                        "ComposeStackTrace -> $$compose:\n"
                        "    1:1:void ScreenKt.Screen():32:32 -> m$1234\n")
        for path, config in [(self.gradle, self.gradle), (self.app, self.app / "r8")]:
            (path / "mapping.txt").write_text(self.mapping)
            (config / "configuration.txt").write_text("# local path\n-keep class Main {\n  void start();\n}\n")
            (config / "seeds.txt").write_text("Main\nMain: void start()\n")

    def compare(self):
        with redirect_stdout(io.StringIO()):
            compare_shrinker(self.gradle, self.app)

    def test_ignore_provenance_and_obfuscation_names(self):
        (self.app / "mapping.txt").write_text(self.mapping.replace(" -> a:", " -> b:"))
        (self.app / "r8/configuration.txt").write_text("# different checkout\n-keep class Main { void start(); }\n")
        self.compare()

    def test_keep_members_and_seeds_are_checked(self):
        for name, change in [("configuration.txt", "-keep class Main { void stop(); }"),
                             ("seeds.txt", "Main\n")]:
            file = self.app / "r8" / name
            before = file.read_text()
            file.write_text(change)
            with self.subTest(name=name), self.assertRaises(AssertionError):
                self.compare()
            file.write_text(before)

    def test_compose_line_edits_and_duplicates_are_detected(self):
        for text in [self.mapping.replace("32:32", "33:33"),
                     self.mapping + self.mapping.splitlines(keepends=True)[-1]]:
            (self.app / "mapping.txt").write_text(text)
            with self.assertRaises(AssertionError):
                self.compare()


class Resources(unittest.TestCase):
    table = """Package name=demo id=7f
    resource 0x7f010000 attr/gravity
      () (attr) type=enum size=2
        top(0x7f020000)=0x00000001
        bottom(0x7f020001)=0x00000002
    resource 0x7f030000 string/label
      () "Title "
      (fr) "Titre"
    resource 0x7f040000 array/menu
      () (array) size=2
        "first"
        "last"
"""
    tree = """N: android=http://schemas.android.com/apk/res/android (line=1)
  E: item (line=2)
    A: label="(line=3)"
"""

    def compare(self, table=None, tree=None, entry="res/a"):
        with TemporaryDirectory() as directory:
            files = [Path(directory) / name for name in ("gradle.apk", "tandoor.apk")]
            for path in files:
                with ZipFile(path, "w") as apk:
                    for name in ("AndroidManifest.xml", "res/a", "res/b.xml"):
                        apk.writestr(name, b"\x03\x00\x08\x00" + path.name.encode())

            def dump(path, kind, *args):
                if kind == "resources":
                    return table if path == files[1] and table is not None else self.table
                self.assertEqual(kind, "xmltree")
                return tree if path == files[1] and args[-1] == entry and tree is not None else self.tree

            with patch("duckduckgo_release.dump", dump), redirect_stdout(io.StringIO()):
                compare_resources(*files)

    def test_enum_order_and_source_locations(self):
        lines = self.table.split("\n")
        lines[3], lines[4] = lines[4], lines[3]
        self.compare("\n".join(lines), self.tree.replace("line=1", "line=42").replace("line=2", "line=14"))

    def test_xml_chunk_comparison_only_clears_node_line_numbers(self):
        def xml(line=1, value=4, comment=0, string=1):
            pool = struct.pack("<HHII", 1, 8, 12, string)
            node = struct.pack("<HHIIII", 0x102, 16, 24, line, comment, value) + bytes(4)
            return struct.pack("<HHI", 3, 8, 8 + len(pool) + len(node)) + pool + node

        expected = xml_without_lines(xml())
        self.assertIsNotNone(expected)
        self.assertEqual(expected, xml_without_lines(xml(line=42)))
        for data in (xml(value=5), xml(comment=1), xml(string=2)):
            self.assertNotEqual(expected, xml_without_lines(data))
        self.assertIsNone(xml_without_lines(xml()[:-1]))
        self.assertIsNone(xml_without_lines(struct.pack("<HHIHHI", 3, 8, 16, 0x102, 16, 0)))

    def test_values_configurations_duplicates_and_ordered_arrays(self):
        for before, after in [("Title ", "Title"), ("(fr)", "(es)"), ("0x00000001", "0x00000002"),
                              ("0x7f030000", "0x7f030001"), ("string/label", "string/heading"),
                              ('"first"\n        "last"', '"last"\n        "first"'),
                              ('      (fr) "Titre"\n', ""), ("top(", "bottom(")]:
            with self.subTest(before=before), self.assertRaisesRegex(AssertionError, "resources.arsc"):
                self.compare(self.table.replace(before, after))

    def test_manifest_and_shortened_xml_keep_attribute_values_and_structure(self):
        for entry in ("AndroidManifest.xml", "res/a", "res/b.xml"):
            for before, after in [("line=3", "line=99"), ("item", "other"), ("label", "text")]:
                with self.subTest(entry=entry, before=before), self.assertRaisesRegex(AssertionError, entry):
                    self.compare(tree=self.tree.replace(before, after), entry=entry)


class Metadata(unittest.TestCase):
    def test_agp_directory_numbers_are_not_api_levels(self):
        with TemporaryDirectory() as directory:
            base = Path(directory)
            reference, apk = base / "gradle/app.apk", base / "tandoor/app.apk"
            reference.parent.mkdir()
            output = reference.parent / "output-metadata.json"
            output.write_text("{}")
            self.assertEqual(sidecars(reference, apk), [reference, "", "", apk, "", ""])
            entries = []
            for api, number in [(31, 0), (28, 1)]:
                name = f"baselineProfiles/{number}/app.dm"
                entries.append({"minApi": api, "baselineProfiles": [name]})
                for path in (reference.parent / name, apk.parent / f"profile/{api}/app.dm"):
                    path.parent.mkdir(parents=True)
                    path.touch()
            output.write_text(json.dumps({"baselineProfiles": entries}))
            self.assertEqual(sidecars(reference, apk)[1], reference.parent / "baselineProfiles/1/app.dm")
            (apk.parent / "profile/31/app.dm").unlink()
            with self.assertRaisesRegex(AssertionError, "API levels"):
                sidecars(reference, apk)
            (reference.parent / "baselineProfiles/0/app.dm").unlink()
            with self.assertRaisesRegex(AssertionError, "Gradle .dm inventory"):
                sidecars(reference, apk)


class DexAndProfiles(unittest.TestCase):
    """Build real dex files with D8 and encode profiles with SDK Profgen."""
    rules = "LDemo;\nHSPLDemo;->value()Ljava/lang/String;\n"
    source = ('class Demo { static String value() { return "abc"; } '
              'static int select(int x) { switch(x) { case 0: return 1; case 99: return 2; default: return 3; } } }\n'
              'class Alpha {}')

    @classmethod
    def setUpClass(cls):
        sdk = Path(os.environ.get("ANDROID_HOME", ""))
        tools = sdk / "cmdline-tools" / os.getenv("TANDOOR_CMDLINE_TOOLS", "latest")
        cls.d8 = sdk / "build-tools/36.0.0/d8"
        cls.profgen = tools / "bin/profgen"
        if "TANDOOR_CMDLINE_TOOLS" not in os.environ and (
                not cls.d8.exists() or not cls.profgen.exists()
                or "Pkg.Revision=24.0" not in (tools / "source.properties").read_text()):
            raise unittest.SkipTest("Requires SDK command-line tools 24.0 and build tools 36.0.0")
        work = TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.root = Path(work.name)
        subprocess.run(["javac", "-cp", sdk_classpath(), "-d", cls.root,
                        Path(__file__).with_name("ReleaseParity.java")], check=True)
        cls.base = cls.build("base", cls.source)

    @classmethod
    def build(cls, name, source, split=False):
        folder = cls.root / name
        folder.mkdir()
        java = folder / f"{name}.java"
        java.write_text(source)
        subprocess.run(["javac", "--release", "11", "-g:source,lines", java], check=True)
        inputs = sorted(folder.glob("*.class"))
        dex = {}
        for i, group in enumerate([[c] for c in inputs] if split else [inputs], 1):
            out = folder / f"{i}.zip"
            subprocess.run([cls.d8, "--min-api", "28", "--release", "--output", out, *group], check=True)
            with ZipFile(out) as archive:
                dex["classes.dex" if i == 1 else f"classes{i}.dex"] = archive.read("classes.dex")
        return cls.package(folder, dex, cls.rules)

    @classmethod
    def package(cls, folder, dex, rules, version="v0_1_0_p"):
        folder.mkdir(exist_ok=True)
        apk = folder / "app.apk"
        with ZipFile(apk, "w") as archive:
            for name, data in dex.items():
                archive.writestr(name, data)
        text, prof, meta = (folder / name for name in ("rules.txt", "baseline.prof", "baseline.profm"))
        text.write_text(rules)
        subprocess.run([cls.profgen, "bin", text, "--apk", apk, "-o", prof, "-om", meta, "-pf", version], check=True)
        with ZipFile(apk, "a") as archive:
            archive.write(prof, "assets/dexopt/baseline.prof")
            archive.write(meta, "assets/dexopt/baseline.profm")
        return apk

    def check(self, other, error=None, p="", s=""):
        result = subprocess.run(["java", "-cp", str(self.root) + os.pathsep + sdk_classpath(), "ReleaseParity",
                                 self.base, "", "", other, p, s], capture_output=True, text=True)
        if error is None:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn(error, result.stderr)

    def test_multidex_renumbering_including_profile_indexes(self):
        self.check(self.build("split", self.source, split=True))

    def test_missing_class_changed_method_and_literal(self):
        for name, source, error in [
                ("missing", self.source.split("\n")[0], "Gradle only dex class LAlpha;"),
                ("method", self.source.replace("Alpha {}", "Alpha { void run() {} }"), "LAlpha; .method run()V"),
                ("switch", self.source.replace("case 99:", "case 98:"), "select(I)I"),
                ("literal", self.source.replace("abc", "xyz"), 'const-string v0, "xyz"')]:
            with self.subTest(name=name):
                self.check(self.build(name, source), error)

    def test_method_flags_metadata_and_install_profiles(self):
        with ZipFile(self.base) as archive:
            dex = {"classes.dex": archive.read("classes.dex")}
        changed = self.package(self.root / "flags", dex, self.rules.replace("HSP", "SP"))
        self.check(changed, "method HSPLDemo;->value()Ljava/lang/String;")
        alternate = self.package(self.root / "type", dex, self.rules.replace("LDemo;\n", "LAlpha;\n"))
        wrong = self.root / "metadata.apk"
        with ZipFile(self.base) as source, ZipFile(wrong, "w") as output:
            for name in source.namelist():
                output.writestr(name, (alternate.parent / "baseline.profm").read_bytes()
                                if name.endswith(".profm") else source.read(name))
        self.check(wrong, "metadata LAlpha;")

        def dm(source):
            path = source.with_suffix(".dm")
            with ZipFile(path, "w") as archive:
                for ext in ("prof", "profm"):
                    archive.write(source.parent / f"baseline.{ext}", f"primary.{ext}")
            return path

        s = dm(self.package(self.root / "s", dex, self.rules, "v0_1_5_s"))
        p = dm(self.base)
        self.check(self.base, p=p, s=s)
        self.check(self.base, "API 28 .dm missing method", p=dm(changed), s=s)
        self.check(self.base, "expected V0_1_5_S", p=p, s=p)

    def test_wrong_dex_checksum_fails_before_comparing_rules(self):
        changed = self.build("stale", self.source.replace("abc", "new"))
        with ZipFile(changed) as archive, ZipFile(self.base) as source, ZipFile(self.root / "stale.apk", "w") as output:
            for name in source.namelist():
                output.writestr(name, archive.read(name) if name.endswith(".dex") else source.read(name))
        self.check(self.root / "stale.apk", "Wrong dex checksum")
