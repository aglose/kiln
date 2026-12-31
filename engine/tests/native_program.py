"""Hosted Linux check of the real protocol, including failed and partial native requests."""
import os
from pathlib import Path
import shlex
import shutil
import sys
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


if __name__ == "__main__":
    with TemporaryDirectory(prefix="native-d8-") as tmp:
        check(Path(tmp).resolve())
