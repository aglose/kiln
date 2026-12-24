"""Exercise the archive checks used before extracting or uploading a release."""
import hashlib
from io import BytesIO
from pathlib import Path
import tarfile
import tempfile
import unittest

from verify_archive import verify


class Download(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.version = "v1.2.3"
        self.commit = "a" * 40
        self.platform = "linux-x64"
        self.name = f"kiln-{self.version}-{self.platform}"
        self.archive = self.root / (self.name + ".tar.gz")

    def package(self, mode=0o755, kind=tarfile.REGTYPE, extra=False):
        with tarfile.open(self.archive, "w:gz") as tar:
            directory = tarfile.TarInfo(self.name)
            directory.type = tarfile.DIRTYPE
            tar.addfile(directory)
            files = {"COMMIT": (self.commit + "\n").encode(), "VERSION": (self.version + "\n").encode(),
                     "LICENSE": (Path(__file__).resolve().parents[2] / "LICENSE").read_bytes(),
                     "kiln": b"executable"}
            if extra:
                files["unexpected"] = b"extra"
            for name, data in files.items():
                entry = tarfile.TarInfo(f"{self.name}/{name}")
                if name == "kiln":
                    entry.mode, entry.type = mode, kind
                    if kind == tarfile.SYMTYPE:
                        entry.linkname = "VERSION"
                        data = b""
                entry.size = len(data)
                tar.addfile(entry, BytesIO(data))
        checksum = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        (self.root / "SHA256SUMS").write_text(f"{checksum}  {self.archive.name}\n")

    def check(self):
        verify(self.root, self.platform, self.version, self.commit)

    def test_source_and_digest(self):
        self.package()
        self.check()
        with self.assertRaisesRegex(ValueError, "COMMIT"):
            verify(self.root, self.platform, self.version, "b" * 40)
        self.archive.write_bytes(b"incomplete")
        with self.assertRaisesRegex(ValueError, "Checksum"):
            self.check()

    def test_invalid_archives_with_consistent_checksums(self):
        for args in ({"mode": 0o644}, {"kind": tarfile.SYMTYPE}, {"extra": True}):
            with self.subTest(args=args), self.assertRaises(ValueError):
                self.package(**args)
                self.check()
