from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from kotlinconf_about import INPUTS, android_index, resource


class AndroidIndex(unittest.TestCase):
    def test_default_android_variant_has_no_matching_classpath(self):
        actual = resource("androidMain", ["androidCompileClasspath", "androidRuntimeClasspath"])
        self.assertEqual(actual, b'{"libraries":[],"licenses":{}}')

    def test_matching_classpaths_require_real_library_resolution(self):
        for suffix in ("CompileClasspath", "RuntimeClasspath"):
            with self.subTest(suffix=suffix), self.assertRaisesRegex(ValueError, "androidMain" + suffix):
                resource("androidMain", ["androidRuntimeClasspath", "androidMain" + suffix])

    def test_migration_refuses_unreviewed_build_configuration(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in INPUTS:
                file = root / name
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text("aboutLibraries { collect.all = true }")
            with self.assertRaisesRegex(ValueError, "AboutLibraries inputs"):
                android_index(root)
