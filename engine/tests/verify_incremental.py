"""Exercise the clean oracle on warm edits, a restart, a failed edit and stale outputs."""
import os
import shutil
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
from aidl_apt import tandoor, tandoor_bin, tandoor_env
from kapt import write


def check(root):
    env = {"TANDOOR_VERIFY_INCREMENTAL": "1", "TANDOOR_CACHE": "on",
           "TANDOOR_OUT": str(root.parent / "warm")}
    write(root, "tandoor.xdl", 'project { name "verify", tools { kotlin "2.3.0" } }')
    write(root, "api/tandoor.xdl", "jvmLibrary {}")
    write(root, "use/tandoor.xdl", "jvmLibrary { dependencies { implementation [:projects.api] } }")
    source = write(root, "api/src/main/kotlin/Api.kt", "package sample\nfun value(): Int = 1\n")
    original = source.read_text()
    edit = "package sample\nfun value(): Long = 2L\n"
    write(root, "use/src/main/kotlin/Use.kt", "package sample\nfun result() = value()\n")
    write(root, "use/src/main/kotlin/Other.kt", "package sample\nfun other() = 42\n")

    def build(*args, ok=True):
        report = tandoor(root, "build", ":use", *args, env=env, ok=ok)
        if ok:
            assert report["incrementalVerified"] is True, report
        return report

    def stop():
        subprocess.run([tandoor_bin(), "stop"], cwd=root, env=tandoor_env(env), check=True)

    try:
        build()
        source.write_text(edit)
        build("--locked", "--offline")
        why = tandoor(root, "why", ":use", env=env)
        step = next(s for s in why["steps"] if s["step"] == ":use kotlin")
        prediction = step["lookup_prediction"]
        assert prediction["directReaders"] == ["use/src/main/kotlin/Use.kt"], prediction
        assert prediction["sources"] == 2, prediction
        # A warm server must reread the lock even when its size and mtime match.
        lock = root / "tandoor.lock"
        original_lock = lock.read_bytes()
        stamp = lock.stat()
        lock.write_bytes(b"!" + original_lock[1:])
        os.utime(lock, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        assert "tandoor.lock" in str(build("--locked", "--offline", ok=False))
        lock.unlink()
        assert "tandoor.lock" in str(build("--locked", "--offline", ok=False))
        lock.write_bytes(original_lock)
        assert not build("--locked", "--offline")["steps"]
        stop()
        assert not build("--once")["steps"]
        other = root.parent / "second-checkout"
        shutil.copytree(root, other, ignore=shutil.ignore_patterns(".tandoor"))
        # Only a cold compilation publishes a Kotlin action. Restore that first revision.
        (other / source.relative_to(root)).write_text(original)
        restored = tandoor(other, "build", ":use", "--once", "--locked", "--offline",
                           env={**env, "TANDOOR_OUT": str(root.parent / "restored")})
        assert any(s["why"] == "restored from the action cache" for s in restored["steps"]), restored
        source.write_text(original)
        build()
        source.write_text("package sample\nfun value(\n")
        build(ok=False)
        source.write_text(edit)
        build()
        # An orphan in the compiler output must fail even if the JAR was reused.
        extra = Path(env["TANDOOR_OUT"]) / "main/use/kotlin/orphan.class"
        extra.write_bytes(b"stale")
        failed = build(ok=False)
        assert "extra main/use/kotlin/orphan.class" in str(failed), failed
        assert "no completed build" in str(tandoor(root, "why", ":use", env=env, ok=False))
        extra.unlink()
        build()
    finally:
        stop()


if __name__ == "__main__":
    os.environ.pop("CI", None)
    os.environ.pop("TANDOOR_REMOTE_CACHE_URL", None)
    with TemporaryDirectory() as directory:
        check(Path(directory).resolve() / "project")
    print("Verified direct readers, restart, undo, recovery, redo and stale output detection.")
