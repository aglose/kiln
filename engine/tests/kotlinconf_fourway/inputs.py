"""Stage the three ordered JVM classpaths of the pinned KotlinConf core project."""
import hashlib
import os
from pathlib import Path
import re
from tempfile import TemporaryDirectory


SECTIONS = {"tool kotlin": "compiler", "tool serialization": "plugin", "compile :core@jvm": "deps"}


def _entries(lock):
    libraries = {}
    sections = {}
    current = None
    for number, line in enumerate(lock.read_text().splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            current = line[1:-1]
            if current in SECTIONS:
                if current in sections:
                    raise ValueError(f"{lock}:{number}: duplicate [{current}]")
                sections[current] = []
        elif current is None:
            fields = line.split()
            if len(fields) < 4 or fields[0] != "library":
                raise ValueError(f"{lock}:{number}: expected a library")
            libraries.setdefault(fields[1], []).append(fields[2:4])
        elif current in SECTIONS:
            sections[current].append(line)

    for section, folder in SECTIONS.items():
        names = sections.get(section)
        if not names or len(set(names)) != len(names):
            raise ValueError(f"{lock}: missing, empty or repeated entries in [{section}]")
        for index, name in enumerate(names):
            # The benchmark uses ordinary JVM modules with a single jar per coordinate.
            parts = name.split(":")
            if len(parts) != 3 or any(not re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.+-]*", p) for p in parts):
                raise ValueError(f"{lock}: unsupported classpath entry {name!r}")
            if len(libraries.get(name, [])) != 1:
                raise ValueError(f"{lock}: expected one library for {name}")
            filename, digest = libraries[name][0]
            if not re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.+-]*\.jar", filename):
                raise ValueError(f"{lock}: invalid jar name {filename!r}")
            if not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise ValueError(f"{lock}: invalid SHA-256 for {name}")
            yield Path(folder) / f"{index:04}-{filename}", parts, filename, digest


def _copy(store, gradle, parts, filename, digest, output):
    # Tandoor can use Gradle's cache instead of duplicating a jar in its own store.
    # Never mask damage to an existing Tandoor entry by switching to the other cache.
    own = store / "files" / digest / filename
    if own.exists() or own.is_symlink():
        candidates = [own]
    else:
        candidates = sorted(gradle.joinpath(*parts).glob(f"*/{filename}"))
    if not candidates:
        raise FileNotFoundError(f"Missing locked jar {filename} in {store} and {gradle}")
    for source in candidates:
        if source.is_symlink() or not source.is_file():
            raise ValueError(f"Expected a regular jar at {source}")
        checksum = hashlib.sha256()
        with source.open("rb") as src, output.open("wb") as dst:
            while chunk := src.read(1024 * 1024):
                checksum.update(chunk)
                dst.write(chunk)
        if checksum.hexdigest() == digest:
            output.chmod(0o444)
            return
    raise ValueError(f"SHA-256 mismatch for {filename}, expected {digest}")


def stage(root: Path, lock: Path, store: Path):
    """Publish read-only JARs as root/tools, returning relative paths and SHA-256s.

    Sort each folder lexically to reproduce Tandoor's classpath order. The store
    is TANDOOR_STORE or ~/.cache/tandoor. GRADLE_USER_HOME defaults to ~/.gradle.
    """
    target = root / "tools"
    if target.exists() or target.is_symlink():
        raise FileExistsError(target)
    gradle = Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle")
    gradle = gradle / "caches/modules-2/files-2.1"
    root.mkdir(parents=True, exist_ok=True)
    manifest = {}
    with TemporaryDirectory(dir=root) as work:
        tools = Path(work) / "tools"
        for path, parts, filename, digest in _entries(lock):
            output = tools / path
            output.parent.mkdir(parents=True, exist_ok=True)
            _copy(store, gradle, parts, filename, digest, output)
            manifest[(Path("tools") / path).as_posix()] = digest
        tools.rename(target)
    return manifest
