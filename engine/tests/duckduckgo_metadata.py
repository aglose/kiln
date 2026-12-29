"""Stage only positive Maven Central descriptors for the pinned DuckDuckGo job."""
from hashlib import sha256
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

# Repos::kept namespaces descriptors by repository URL, group, module and version.
CENTRAL = "https://repo.maven.apache.org/maven2/"
NAMESPACE = "repo.maven.apache.org-" + sha256(CENTRAL.encode()).hexdigest()[:8]


def transfer(store, cache, *, restore):
    live = store / "metadata" / NAMESPACE
    source, destination = (cache, live) if restore else (live, cache)
    destination.parent.mkdir(parents=True, exist_ok=True)
    if os.path.lexists(destination):
        raise ValueError("Expected an empty cache destination")
    with TemporaryDirectory(dir=destination.parent) as work:
        staged = Path(work) / "metadata"
        digest = copy_descriptors(source, staged)
        if restore:
            manifest = cache / "SHA256"
            if manifest.is_symlink() or manifest.read_text() != digest:
                raise ValueError("DuckDuckGo metadata cache checksum mismatch")
        else:
            (staged / "SHA256").write_text(digest)
        staged.rename(destination)


def copy_descriptors(source, destination):
    checks = sha256()
    count = size = 0
    if source.resolve(strict=True) != source:
        raise ValueError("Redirected metadata root")
    for path in sorted(source.glob("*/*/*")):
        if path.suffix not in {".pom", ".module"}:
            continue
        if path.resolve(strict=True) != path or not path.is_file():
            raise ValueError("Unexpected Maven descriptor")
        data = path.read_bytes()
        if not data:  # Empty module files record a missing descriptor.
            continue
        relative = path.relative_to(source)
        checks.update(bytes(relative) + b"\0" + sha256(data).digest())
        output = destination / relative
        output.parent.mkdir(parents=True, exist_ok=True)
        with output.open("xb") as handle:
            handle.write(data)
        count += 1
        size += len(data)
    if not count:
        raise ValueError("No Maven Central descriptors")
    print(f"Staged {count} Maven Central descriptors ({size} bytes)")
    return checks.hexdigest()


if __name__ == "__main__":
    mode, = sys.argv[1:]
    if mode not in ("save", "restore"):
        sys.exit("Expected save or restore")
    transfer(Path(os.environ["TANDOOR_STORE"]), Path(os.environ["RUNNER_TEMP"]) / "ddg-central",
             restore=mode == "restore")
