from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from duckduckgo_metadata import NAMESPACE, transfer


class MavenDescriptors(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.store, self.cache, self.next = root / "store", root / "cache", root / "next"
        self.path = Path("org.example/library")
        self.live = self.store / "metadata" / NAMESPACE / self.path
        self.live.mkdir(parents=True)
        (self.live / "1.pom").write_bytes(b"<project/>")

    def test_only_positive_central_descriptors_reach_fresh_store(self):
        (self.live / "1.module").write_bytes(b"{}")
        for name, data in (("2.module", b""), ("1.none", b""), ("1.jar.sum", b"sha"), ("1.jar", b"data")):
            (self.live / name).write_bytes(data)
        other = self.store / "metadata/other" / self.path
        other.mkdir(parents=True)
        (other / "1.pom").write_bytes(b"unrelated")
        transfer(self.store, self.cache, restore=False)
        self.assertEqual({p.name for p in self.cache.rglob("*") if p.is_file()}, {"1.pom", "1.module", "SHA256"})
        transfer(self.next, self.cache, restore=True)
        self.assertEqual((self.next / "metadata" / NAMESPACE / self.path / "1.pom").read_bytes(), b"<project/>")

    def test_changed_or_redirected_descriptor_blocks_reuse(self):
        transfer(self.store, self.cache, restore=False)
        path = self.cache / self.path / "1.pom"
        path.write_bytes(b"changed")
        with self.assertRaises(ValueError):
            transfer(self.next, self.cache, restore=True)
        self.assertFalse((self.next / "metadata" / NAMESPACE).exists())
        path.unlink()
        path.symlink_to(self.live / "1.pom")
        with self.assertRaises(ValueError):
            transfer(self.next, self.cache, restore=True)
