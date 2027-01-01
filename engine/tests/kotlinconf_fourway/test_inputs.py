"""Tests for copying the verified libraries of the race without a build or network."""
import hashlib
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from kotlinconf_fourway.fixture import COROUTINES, JUNIT  # noqa: E402
from kotlinconf_fourway.inputs import FILES, libraries  # noqa: E402


class Libraries(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name)
        self.root, self.lock, self.store = base / "project", base / "tandoor.lock", base / "store"
        env = patch.dict(os.environ, GRADLE_USER_HOME=str(base / "gradle"))
        env.start()
        self.addCleanup(env.stop)
        self.gradle = base / "gradle/caches/modules-2/files-2.1"
        self.sources, rows = {}, []
        for coordinate in FILES[COROUTINES] + FILES[JUNIT]:
            _, name, version = coordinate.split(":")
            digest = hashlib.sha256(name.encode()).hexdigest()
            path = self.store / "files" / digest / f"{name}-{version}.jar"
            path.parent.mkdir(parents=True)
            path.write_bytes(name.encode())
            self.sources[name] = path
            rows.append(f"library {coordinate} {path.name} {digest} ?")
        self.text = "\n".join(rows) + "\n"
        self.lock.write_text(self.text)

    def fallback(self, folder, data):
        path = self.gradle / "junit/junit/4.13.2" / folder / "junit-4.13.2.jar"
        path.parent.mkdir(parents=True)
        path.write_bytes(data)

    def test_verified_independent_read_only_copies(self):
        result = libraries(self.root, [COROUTINES, JUNIT], self.lock, self.store)
        self.assertEqual([p.name for p in result[JUNIT]], ["junit-4.13.2.jar", "hamcrest-core-1.3.jar"])
        self.sources["junit"].write_bytes(b"changed in the original store")
        self.assertEqual(result[JUNIT][0].read_bytes(), b"junit")
        self.assertEqual(result[JUNIT][0].stat().st_mode & 0o222, 0)

    def test_only_a_verified_gradle_copy_can_fill_a_missing_jar(self):
        self.sources["junit"].unlink()
        with self.assertRaises(FileNotFoundError):
            libraries(self.root / "a", [JUNIT], self.lock, self.store)
        self.fallback("a", b"wrong")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            libraries(self.root / "b", [JUNIT], self.lock, self.store)
        self.fallback("b", b"junit")
        self.assertEqual(libraries(self.root / "c", [JUNIT], self.lock, self.store)[JUNIT][0].read_bytes(), b"junit")

    def test_damaged_tandoor_entry_cannot_fall_back_to_gradle(self):
        self.sources["junit"].write_bytes(b"wrong")
        self.fallback("b", b"junit")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            libraries(self.root, [JUNIT], self.lock, self.store)

    def test_missing_ambiguous_and_unsafe_lock_entries_fail_closed(self):
        row = self.text.splitlines()[1]
        digest = self.sources["junit"].parent.name
        for i, new in enumerate(["", row + "\n" + row, row.replace(" junit-", " ../junit-"), row.replace(digest, "bad-sha")]):
            self.lock.write_text(self.text.replace(row, new))
            with self.subTest(new=new), self.assertRaises(ValueError):
                libraries(self.root / str(i), [JUNIT], self.lock, self.store)


if __name__ == "__main__":
    unittest.main()
