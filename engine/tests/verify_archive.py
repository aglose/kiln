"""Verify the Kiln download before extracting or attaching it to a draft."""
import hashlib
from pathlib import Path
import re
import sys
import tarfile


def verify(folder, platform, version, commit):
    if version and not re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version):
        raise ValueError("Expected a stable version tag such as v1.2.3")
    if platform not in ("linux-x64", "macos-arm64") or not re.fullmatch("[0-9a-f]{40}", commit):
        raise ValueError("Invalid platform or commit")
    name = "-".join(filter(None, ("kiln", version, platform)))
    archive = folder / f"{name}.tar.gz"
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    if (folder / "SHA256SUMS").read_text() != f"{checksum}  {archive.name}\n":
        raise ValueError(f"Checksum mismatch for {archive.name}")

    expected = {"VERSION": (version or "snapshot").encode() + b"\n",
                "COMMIT": commit.encode() + b"\n", "LICENSE": (Path(__file__).resolve().parents[2] / "LICENSE").read_bytes()}
    with tarfile.open(archive, "r:gz") as bundle:
        members = {m.name: m for m in bundle}
        paths = {name, f"{name}/kiln", *(f"{name}/{key}" for key in expected)}
        if len(bundle.getmembers()) != len(paths) or members.keys() != paths:
            raise ValueError(f"Unexpected archive entries in {archive.name}")
        if not members[name].isdir() or not all(m.isfile() for k, m in members.items() if k != name):
            raise ValueError("Archive contains links or special files")
        cli = members[f"{name}/kiln"]
        if not cli.mode & 0o100 or not cli.size:
            raise ValueError("Missing executable")
        for key, content in expected.items():
            if bundle.extractfile(f"{name}/{key}").read() != content:
                raise ValueError(f"{key} does not match the checkout")
    print(f"Verified {archive.name} at {commit}")


if __name__ == "__main__":
    verify(Path(sys.argv[1]), *sys.argv[2:])
