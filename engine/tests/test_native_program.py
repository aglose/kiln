"""Private D8 must not pass its build-time check via the JVM fallback."""
import importlib.util
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("d8_recipe", Path(__file__).resolve().parents[1] / "native_program.py")
recipe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(recipe)


class NativeProgram(unittest.TestCase):
    def test_a_fresh_store_has_a_writable_download_directory(self):
        with TemporaryDirectory() as tmp:
            folder = Path(tmp) / "build"
            downloads = Path(tmp) / "fresh"
            def run(cmd, **kwargs):
                target = folder / "store/files/checksum"
                target.mkdir()
                self.assertTrue((downloads / "files/checksum").is_dir())
                raise StopIteration
            with patch.object(recipe, "store", return_value=downloads), patch.dict(recipe.os.environ, TANDOOR="engine"), \
                    patch.object(recipe.subprocess, "run", side_effect=run), self.assertRaises(StopIteration):
                recipe.build(tmp, folder, [])

    def test_fail_closed(self):
        same = {"app.apk": "abc", "warnings": []}
        good = {"completed": 2, "fallback": False}
        for files, stats in [(same, {}), (same, dict(good, completed=0)), (same, dict(good, fallback=True)),
                             (dict(same, warnings=["new"]), good), (dict(same, extra="123"), good)]:
            with self.subTest(files=files, stats=stats), patch.object(recipe, "build", side_effect=[(same, {}), (files, stats)]):
                with self.assertRaises(RuntimeError):
                    recipe.check(None, None, [], "")

    def test_keeps_all_reports_and_dex_files(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            names = ["out/debug/app/app-debug.apk", "out/debug/app/d8.json", "out/debug/app/dex-graph",
                     "out/debug/app/r8/r8.json", "out/debug/app/r8/resources.txt", "store/dex/a/b.dex"]
            for name in [*names, "out/debug/state.json", "out/debug/program.log"]:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("first")
            before = recipe.outputs(root / "out", root / "store")
            self.assertEqual(set(before), set(names))
            for name in names:
                (root / name).write_text("second")
                self.assertNotEqual(before[name], recipe.outputs(root / "out", root / "store")[name])

    def test_key_covers_versions_bytes_and_order(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            text = ("library a:b:1 a.jar " + "1" * 64 + " google\nlibrary c:d:1 c.jar " + "2" * 64 +
                    " google\n\n[tool d8]\na:b:1\nc:d:1\n\n[tool worker]\nc:d:1\n")
            def key(source):
                (root / "tandoor.lock").write_text(source)
                return recipe.key(root)
            original = key(text)
            self.assertNotEqual(original, key(text.replace("a:b:1", "a:b:2")))
            self.assertNotEqual(original, key(text.replace("1" * 64, "3" * 64)))
            self.assertNotEqual(original, key(text.replace("a:b:1\nc:d:1", "c:d:1\na:b:1")))

    def test_only_an_existing_resource_log_variable_on_the_jvm_can_differ(self):
        log = "out/release/app/r8/resources.txt"
        files = {log: "ref", "out/release/app/r8/r8.json": "json", "warnings": ["one"],
                 "out/release/app/assets/r8/resources.txt": "other", "out/release/app/app.apk": "apk", "signed": True}
        control = {**files, log: "repeat"}
        candidate = {**files, log: "third"}
        recipe.compare_shrink(files, control, candidate)
        recipe.compare_shrink(files, files, files)
        with self.assertRaises(RuntimeError):
            recipe.compare_shrink(files, files, candidate)
        for path in files:
            missing = candidate.copy()
            del missing[path]
            with self.assertRaises(RuntimeError):
                recipe.compare_shrink(files, control, missing)
            if path != log:
                with self.assertRaises(RuntimeError):
                    recipe.compare_shrink(files, control, {**candidate, path: "changed"})
                with self.assertRaises(RuntimeError):
                    recipe.compare_shrink(files, {**control, path: "changed"}, candidate)

    def test_reflection_covers_untraced_implementations_and_annotated_fields(self):
        import shutil
        from zipfile import ZipFile

        if not shutil.which("javac"):
            self.skipTest("requires a JDK")
        spec = importlib.util.spec_from_file_location("native_r8", recipe.WORKER.parent / "native_r8.py")
        scanner = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(scanner)
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            api, impl = root / "Api.java", root / "Impl.java"
            api.write_text("package com.android.tools.r8.metadata; public interface Api {}")
            impl.write_text("""package renamed;
class Impl implements com.android.tools.r8.metadata.Api { }
class Indirect extends Impl { }
class Fields { static final long tag = 123L; @Deprecated String value; }
class Derived extends Fields { }
class Other { }
""")
            recipe.subprocess.run(["javac", "-proc:none", "-d", root, api, impl], timeout=30, check=True)
            jar = root / "locked.jar"
            with ZipFile(jar, "w") as archive:
                for compiled in root.rglob("*.class"):
                    archive.write(compiled, compiled.relative_to(root))
            found = scanner.records([jar])["reflection"]
            self.assertEqual({item["type"] for item in found}, {
                "com.android.tools.r8.metadata.Api", "renamed.Impl", "renamed.Indirect",
                "renamed.Fields", "renamed.Derived"})
            self.assertTrue(all(item["allDeclaredFields"] and item["allDeclaredConstructors"]
                                and item["allDeclaredMethods"] for item in found))
