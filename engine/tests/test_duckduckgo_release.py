"""Exercise release comparison failures without compiling the whole application."""
from contextlib import redirect_stdout
import io
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from duckduckgo_release import compare_shrinker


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
