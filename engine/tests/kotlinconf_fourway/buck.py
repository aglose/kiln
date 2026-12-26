"""Stage the Apple silicon Buck2 worker for the KotlinConf core JVM comparison.

The worker uses the gRPC transport shipped in the local Gradle module cache.
For a clean Apple silicon Mac, populate a separate cache before the offline run
from the repository root (the adapter verifies every SHA-256 before use).

    export KOTLINCONF_BUCK_LIBS="$HOME/.cache/kotlinconf-buck"
    mkdir -p "$KOTLINCONF_BUCK_LIBS"
    while read -r digest path; do
      curl -fsSL --retry 3 -o "$KOTLINCONF_BUCK_LIBS/${path##*/}" "https://repo.maven.apache.org/maven2/$path" || break
    done < engine/tests/kotlinconf_fourway/buck/transport.sha256
"""
import hashlib
from pathlib import Path
import platform
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile


FILES = Path(__file__).resolve().parent / "buck"


def _transport(directory, env):
    cache = Path(env.get("GRADLE_USER_HOME") or Path.home() / ".gradle") / "caches/modules-2/files-2.1"
    for line in (FILES / "transport.sha256").read_text().splitlines():
        digest, ref = line.split()
        group, artifact, version, name = ref.rsplit("/", 3)
        if env.get("KOTLINCONF_BUCK_LIBS"):
            candidates = [Path(env["KOTLINCONF_BUCK_LIBS"]) / name]
        else:
            candidates = (cache / group.replace("/", ".") / artifact / version).glob(f"*/{name}")
        for candidate in candidates:
            if candidate.is_file() and not candidate.is_symlink():
                data = candidate.read_bytes()
                if hashlib.sha256(data).hexdigest() == digest:
                    (directory / name).write_bytes(data)
                    break
        else:
            raise ValueError(f"Missing or invalid {name}. See buck.py for KOTLINCONF_BUCK_LIBS setup")


def prepare(root: Path, env: dict):
    """Return a local Buck2 build, its exported JAR and a project-scoped stop command."""
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise ValueError("Buck2 worker transport requires macOS arm64")
    root = root.resolve()
    java = Path(env["JAVA_HOME"]) / "bin"
    worker = root / "tools/worker"
    worker.mkdir()
    _transport(worker, env)
    with TemporaryDirectory(dir=root) as temp:
        subprocess.run([java / "javac", "-J-XX:ActiveProcessorCount=2", "-proc:none", "-d", temp, "-cp",
                        f"{worker}/*:{root}/tools/compiler/*", FILES / "KotlinWorker.java"],
                       env=env, check=True)
        with ZipFile(worker / "worker.jar", "w") as jar:
            for file in sorted(Path(temp).glob("*.class")):
                jar.writestr(file.name, file.read_bytes())

    for name in ("BUCK", "rules.bzl"):
        shutil.copyfile(FILES / name, root / name)
    prelude = root / "prelude"
    prelude.mkdir()
    (prelude / ".buckconfig").touch()
    (prelude / "prelude.bzl").touch()
    (root / ".buckconfig").write_text(f"""[cells]
root = .
prelude = prelude
[build]
execution_platforms = root//:platforms
[buck2]
# Observe immediate edits before timing the next command on macOS.
file_watcher = fs_hash_crawler
persistent_workers_across_commands = true
persistent_worker_idle_timeout_s = 300
[kotlinconf]
java = {java / 'java'}
""")
    buck = env["BUCK2"]
    jar = root / "core.jar"
    return [buck, "build", "//:core", "--local-only", "-j", "2", "--out", str(jar)], jar, [buck, "kill"]
