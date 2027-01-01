"""Give Bazel and Buck2 the library JARs of Tandoor's lock, so that all tools compile against the same bytes."""
import hashlib
import os
from pathlib import Path
import re

from .fixture import COROUTINES, DATETIME, JUNIT, SERIALIZATION

# What each library of the race brings along. Every tool adds Kotlin's standard library by itself.
FILES = {
    COROUTINES: ["org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.11.0"],
    SERIALIZATION: ["org.jetbrains.kotlinx:kotlinx-serialization-core-jvm:1.12.0",
                    "org.jetbrains.kotlinx:kotlinx-serialization-json-jvm:1.12.0"],
    DATETIME: ["org.jetbrains.kotlinx:kotlinx-datetime-jvm:0.8.0"],
    JUNIT: ["junit:junit:4.13.2", "org.hamcrest:hamcrest-core:1.3"],
}


def _entries(lock):
    entries = {}
    for line in lock.read_text().splitlines():
        fields = line.split()
        if len(fields) >= 4 and fields[0] == "library":
            entries.setdefault(fields[1], []).append(fields[2:4])
    return entries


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


def libraries(root: Path, names, lock: Path, store: Path):
    """Copy the JARs of `names` to root/libraries. Returns their paths by library.

    The store is TANDOOR_STORE or ~/.cache/tandoor. GRADLE_USER_HOME defaults to ~/.gradle.
    """
    gradle = Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle") / "caches/modules-2/files-2.1"
    target, entries, result = root / "libraries", _entries(lock), {}
    target.mkdir(parents=True)
    for name in names:
        result[name] = []
        for coordinate in FILES[name]:
            found = entries.get(coordinate, [])
            if len(found) != 1:
                raise ValueError(f"{lock}: expected one library for {coordinate}")
            filename, digest = found[0]
            if not re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.+-]*\.jar", filename) or not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise ValueError(f"{lock}: invalid file or checksum for {coordinate}")
            output = target / filename
            if not output.exists():
                _copy(store, gradle, coordinate.split(":"), filename, digest, output)
            result[name].append(output)
    return result
