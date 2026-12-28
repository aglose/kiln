"""Exercise the Native compiler worker on a host with a stock Kotlin/Native installation."""
import argparse
import hashlib
import os
from pathlib import Path
import platform
import shutil
import subprocess
from tempfile import TemporaryDirectory
import time

from kmp import TANDOOR, VERSION, tandoor, write


def check(root, version, target):
    write(root, "tandoor.xdl", f'project {{ name "native", tools {{ kotlin "{version}" }} }}')
    write(root, "lib/tandoor.xdl", f'''kmpLibrary {{
  {target} {{}}
  kotlin {{ compilerArguments ["-progressive"] }}
}}''')
    source = write(root, "lib/src/commonMain/kotlin/Platform.kt", 'expect fun message(): String')
    actual = write(root, f"lib/src/{target}Main/kotlin/Actual.kt", 'actual fun message() = "Hi"')
    original = actual.read_text()

    def build(*extra, ok=True):
        return tandoor(root, "build", ":lib", "--target", target, "--locked", "--offline", *extra, ok=ok)

    def digest(result):
        return hashlib.sha256(Path(result["klib"]).read_bytes()).hexdigest()

    def workers():
        marker = str(root / ".tandoor/KonanWorker.java")
        processes = subprocess.check_output(["ps", "-Aww", "-o", "pid=,command="], text=True)
        return {int(line.split()[0]) for line in processes.splitlines() if marker in line}

    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    try:
        first = digest(build())
        worker = workers()
        assert len(worker) == 1, worker
        assert not build("--once")["steps"], "cold and warm compiler fingerprints differ"
        actual.write_text(original.replace("Hi", "Hello 🌎"))
        edited = digest(build())
        assert first != edited and worker == workers()
        shutil.rmtree(root / ".tandoor" / target)
        assert digest(build("--once")) == edited, "warm edit differs from clean CLI build"
        assert not build()["steps"]
        source.write_text(source.read_text() + "\nfun broken() = MissingSymbol()")
        assert "MissingSymbol" in str(build(ok=False))
        assert not workers(), "a failed compiler process must be discarded"
        source.write_text(source.read_text().split("\n")[0])
        actual.write_text(original)
        assert digest(build()) == first
        assert len(workers()) == 1 and workers() != worker
    finally:
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        for _ in range(50):
            if not workers():
                break
            time.sleep(.1)
        assert not workers(), "compiler stayed alive after tandoor stop"
    print(f"Kotlin/Native {version} {target} worker reuse, clean parity, repair and shutdown passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", default=VERSION)
    args = parser.parse_args()
    host = {("Darwin", "arm64"): "macosArm64", ("Linux", "x86_64"): "linuxX64"}
    target = host[(platform.system(), platform.machine())]
    for name in ["CI", "TANDOOR_OUT", "JAVA_OPTS", "JAVACMD"]:
        os.environ.pop(name, None)
    os.environ["TANDOOR_KONAN_WORKER"] = "on"
    with TemporaryDirectory() as tmp:
        check(Path(tmp).resolve() / "project with spaces", args.version, target)
