"""Tests for copying verified KotlinConf compiler inputs without a build or network."""
import hashlib
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from .inputs import stage
else:
    from inputs import stage


class StageInputs(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name)
        self.root = base / "project"
        self.lock = base / "tandoor.lock"
        self.store = base / "store"
        gradle = base / "gradle"
        env = patch.dict(os.environ, GRADLE_USER_HOME=str(gradle))
        env.start()
        self.addCleanup(env.stop)
        self.cache = gradle / "caches/modules-2/files-2.1/g/dep/1"
        self.sources = {}
        rows = []
        for name in ["alpha", "zulu", "plugin", "dep"]:
            digest = hashlib.sha256(name.encode()).hexdigest()
            path = self.store / "files" / digest / f"{name}.jar"
            path.parent.mkdir(parents=True)
            path.write_bytes(name.encode())
            self.sources[name] = path
            rows.append(f"library g:{name}:1 {path.name} {digest} ?")
        self.text = "\n".join(rows) + """

[compile :core debug]
g:android-only:1

[compile :core@jvm]
g:dep:1
g:alpha:1

[tool kotlin]
g:zulu:1
g:alpha:1

[tool serialization]
g:plugin:1
"""
        self.lock.write_text(self.text)

    def test_order_hashes_and_independent_read_only_files(self):
        result = stage(self.root, self.lock, self.store)
        self.assertEqual(list(result), ["tools/compiler/0000-zulu.jar", "tools/compiler/0001-alpha.jar",
                                       "tools/plugin/0000-plugin.jar", "tools/deps/0000-dep.jar",
                                       "tools/deps/0001-alpha.jar"])
        self.sources["alpha"].write_bytes(b"changed in the original store")
        for name, digest in result.items():
            path = self.root / name
            self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), digest)
            self.assertEqual(path.stat().st_mode & 0o222, 0)
        with self.assertRaises(FileExistsError):
            stage(self.root, self.lock, self.store)

    def test_only_a_verified_gradle_copy_can_fill_a_missing_jar(self):
        self.sources["dep"].unlink()
        for folder, data in [("a", b"wrong"), ("b", b"dep")]:
            path = self.cache / folder / "dep.jar"
            path.parent.mkdir(parents=True)
            path.write_bytes(data)
        stage(self.root, self.lock, self.store)
        self.assertEqual((self.root / "tools/deps/0000-dep.jar").read_bytes(), b"dep")

    def test_damaged_tandoor_entry_cannot_fall_back_to_gradle(self):
        self.sources["dep"].write_bytes(b"wrong")
        path = self.cache / "b/dep.jar"
        path.parent.mkdir(parents=True)
        path.write_bytes(b"dep")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            stage(self.root, self.lock, self.store)
        self.assertFalse((self.root / "tools").exists())

    def test_missing_and_corrupt_fallback_leave_no_partial_tools(self):
        self.sources["dep"].unlink()
        with self.assertRaises(FileNotFoundError):
            stage(self.root, self.lock, self.store)
        path = self.cache / "a/dep.jar"
        path.parent.mkdir(parents=True)
        path.write_bytes(b"wrong")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            stage(self.root, self.lock, self.store)
        self.assertFalse((self.root / "tools").exists())

    def test_incomplete_ambiguous_and_unsafe_lock_entries_fail_closed(self):
        for old, new in [
            ("[compile :core@jvm]", "[compile :core]"),
            ("[tool kotlin]", "[tool kotlin]\n[tool kotlin]"),
            ("[tool serialization]\ng:plugin:1", "[tool serialization]"),
            ("[tool serialization]\ng:plugin:1", "[tool serialization]\ng:absent:1"),
            ("[tool serialization]\ng:plugin:1", "[tool serialization]\ng:plugin:1\ng:plugin:1"),
            ("dep.jar", "../dep.jar"), ("g:dep:1", "..:dep:1"),
            (self.sources["dep"].parent.name, "bad-sha"),
            ("library g:dep:1", "library g:dep:1 duplicate.jar abc ?\nlibrary g:dep:1"),
        ]:
            self.lock.write_text(self.text.replace(old, new))
            with self.subTest(new=new), self.assertRaises(ValueError):
                stage(self.root, self.lock, self.store)
            self.assertFalse((self.root / "tools").exists())


if __name__ == "__main__":
    unittest.main()
