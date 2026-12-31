"""The comparison with Bazel and Buck2 sees small differences, and ignores only debug data and parameter names."""
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest

import starlark_parity

SOURCE = """package a;
import java.lang.annotation.*;
import java.util.function.*;
@Retention(RetentionPolicy.RUNTIME) @interface Name { String value() default "%(default)s"; }
@Deprecated(since = "%(annotation)s") class X {
    static final String COLOR = "%(color)s";
    static final int LIMIT = %(limit)s;
    static Function<String, String> A = String::trim, B = String::strip, C = String::%(method)s;
    String joined(int n) { return "%(joined)s" + n; }
    String other(int n) { return "b#1 // " + n; }
    String label() { return "%(label)s"; }
    @Name("%(name)s") <T extends %(bound)s> void generic(T t) { new Object() {}; }
}
"""
VALUES = {"default": "d", "annotation": "#1", "color": "#111111", "limit": "1", "method": "trim", "joined": "a",
          "label": "Name: ", "name": "x", "bound": "Number"}


@unittest.skipUnless(shutil.which("javac") and shutil.which("javap"), "needs a JDK")
class Comparison(unittest.TestCase):
    def compiled(self, *flags, template=SOURCE, **changes):
        with TemporaryDirectory() as folder:
            source = Path(folder, "X.java")
            source.write_text(template % {**VALUES, **changes})
            subprocess.run(["javac", "-nowarn", *flags, "-d", folder, source], check=True, stderr=subprocess.DEVNULL)
            return starlark_parity.code([f.read_bytes() for f in sorted(Path(folder).rglob("*.class"))])

    def test_string_use_sites(self):
        template = """
            class Field { static final String A = "%(a)s", B = "%(b)s"; }
            class Load { String a() { return "%(a)s"; } String b() { return "%(b)s"; } }
            class Recipe { String a(int n) { return n + "%(a)s"; } String b(int n) { return n + "%(b)s"; } }
        """
        before = self.compiled(template=template, a="x", b="x ")
        after = self.compiled(template=template, a="x ", b="x")
        for name, left, right in zip(["Field", "Load", "Recipe"], before, after):
            with self.subTest(name=name):
                self.assertNotEqual(left, right)

    def test_enclosing_overload(self):
        template = "class X { void f(int n) { %(a)s } void f(long n) { %(b)s } }"
        local = "class Local {}"
        self.assertNotEqual(self.compiled(template=template, a=local, b=""),
                            self.compiled(template=template, a="", b=local))

    def test_what_counts(self):
        first = self.compiled()
        self.assertEqual(first, self.compiled("-g", "-parameters"))
        for key, value in [("default", "#9"), ("annotation", "#2"), ("color", "#222222"), ("limit", "2"),
                           ("method", "strip"), ("joined", "b#1 // "), ("label", "Name:"), ("label", "Name:  "),
                           ("name", "#3"), ("bound", "Object")]:
            with self.subTest(key=key, value=value):
                self.assertNotEqual(first, self.compiled(**{key: value}))
        self.assertNotEqual(first, self.compiled("--release", "11"))


if __name__ == "__main__":
    unittest.main()
