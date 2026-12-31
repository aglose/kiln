"""Hosted Linux check of the real protocol, including failed and partial native requests."""
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
from unittest.mock import patch
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import native_program as native


def check(tmp):
    project = tmp / "project"
    shutil.copytree(native.WORKER.parent / "example", project, ignore=shutil.ignore_patterns(".tandoor", ".gradle", "build"))
    os.environ["TANDOOR"] = shutil.which("tandoor")
    os.environ.pop("TANDOOR_JAVA_OPTIONS", None)
    here = tmp / "build"
    first, stats = native.build(project, here, [":app"])
    assert not stats
    classes = tmp / "classes"
    classes.mkdir()
    cp = native.compile_classes(project, classes)
    good = f'exec java -XX:+IgnoreUnrecognizedVMOptions "$@" -cp {shlex.quote(cp)} tandoor.Native'
    ping = r"""read -r _ id && read -r _ step && read -r _
printf 'id\t%s\nok\ttrue\n\n' "$id"
read -r _ id
while read -r key value && [ -n "$key" ]; do
    if [ "$key" = out ]; then mkdir -p "$value" && touch "$value/partial"; fi
done
"""
    for name, script in {
        "good": good,
        "broken": "exit 1",
        "dies": ping + "exit 9",
        "warns": ping + r"""printf 'id\t%s\nok\ttrue\nlog\tw: native-only diagnostic\n\n' "$id" """,
        "refuses": ping + r"""printf 'id\t%s\nok\tfalse\nlog\te: rejected\n\n' "$id" """,
        "changed": good,
    }.items():
        directory = tmp / name
        directory.mkdir()
        exe = directory / "d8"
        marker = directory / "started"
        exe.write_text(f"#!/bin/sh\ntouch {shlex.quote(str(marker))}\n{script}\n")
        exe.chmod(0o700)
        pin = native.manifest(project, directory)
        if name == "changed":
            exe.write_text(exe.read_text() + "\n")
        files, stats = native.build(project, here, [":app"], directory, pin)
        assert files == first, name
        assert marker.exists() == (name != "changed"), name
        if name == "good":
            native.used(stats)
        elif name == "warns":
            assert stats["warningRetries"] == 1, stats
        else:
            assert stats["fallback"], name
    print("Private D8, fallback and tampering checks passed.")


def metadata(tmp):
    """A changed worker source invalidates a checked pin even with identical D8 jars."""
    project = tmp / "metadata"
    src = project / "app/src/main"
    (src / "kotlin").mkdir(parents=True)
    (project / "tandoor.xdl").write_text('project { name "metadata", tools { kotlin "2.5.0", androidPlugin "9.3.3" } }')
    (project / "app/tandoor.xdl").write_text("""androidApplication {
  namespace "example.metadata"
  applicationId "example.metadata"
  compileSdk 36
  minSdk 28
  targetSdk 36
}""")
    (src / "AndroidManifest.xml").write_text("<manifest><application/></manifest>")
    (src / "kotlin/Types.kt").write_text("package example.metadata\nclass First\nclass Second\n")
    subprocess.run([os.environ["TANDOOR"], "lock"], cwd=project, check=True, timeout=600)
    here, args = tmp / "build", [":app"]
    baseline, _ = native.build(project, here, args)
    assert any("Unexpected error during rewriting of Kotlin metadata" in w["message"] for w in baseline["warnings"])
    program = tmp / "checked"
    native.make(project, program, args)
    pin = native.sha256(program / "manifest.json")
    fresh, stats = native.build(project, here, args, program, pin)
    assert fresh == baseline
    native.used(stats)
    assert stats["warningRetries"] > 0, stats

    # Build an otherwise valid manifest with the earlier worker's source hash.
    old = tmp / "old"
    old.mkdir()
    marker = old / "started"
    script = old / "d8"
    script.write_text(f"#!/bin/sh\ntouch {shlex.quote(str(marker))}\nexit 1\n")
    script.chmod(0o700)
    for name in ("Dex.java", "Tools.java", "D8Tool.java"):
        current = native.WORKER / "src/tandoor" / name
        if "PREVIOUS_WORKER_DIR" in os.environ:
            source = Path(os.environ["PREVIOUS_WORKER_DIR"]) / name
        else:
            source = tmp / name
            source.write_text("// simulate an earlier binding\n" + current.read_text())
        assert source.read_bytes() != current.read_bytes(), name
        with patch.object(native, "SOURCES", [source if f == current else f for f in native.SOURCES]):
            old_pin = native.manifest(project, old)
        retried, stats = native.build(project, here, args, old, old_pin)
        assert retried == baseline and stats["fallback"] and not marker.exists(), name
    print("Previous worker pin refused before launch. Fresh D8 matched JVM files and metadata warnings.")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="native-d8-") as tmp:
        check(Path(tmp).resolve())
        if "--metadata" in sys.argv:
            metadata(Path(tmp).resolve())
