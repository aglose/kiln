#!/usr/bin/env python3
"""D8 and R8 in a process of their own make the same files as in Tandoor's JVM, and Java takes over from one that fails.

The program here is not compiled ahead of time: a JVM runs its classes. With NATIVE_PROGRAM it is the given one."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import shutil
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import native_program
from kmp import TANDOOR, tandoor

EXAMPLE = Path(__file__).resolve().parents[1] / "example"


def check(tmp):
    project = tmp / "example"
    shutil.copytree(EXAMPLE, project, ignore=shutil.ignore_patterns(".tandoor", ".gradle", "build"))
    env = {k: v for k, v in os.environ.items() if k not in ("TANDOOR_OUT", "TANDOOR_JAVA_OPTIONS", "TANDOOR_NATIVE")} | {"TANDOOR_CACHE": "off"}
    os.environ.clear(), os.environ.update(env, TANDOOR=TANDOOR)
    tandoor(project, "build", ":app", "--variant", "debug", "--once", "--locked")
    shutil.rmtree(project / ".tandoor")
    java = Path(env["JAVA_HOME"])
    (tmp / "classes").mkdir()
    class_path = native_program.compile_classes(project, tmp / "classes", java)
    run = f'"{env["NATIVE_PROGRAM"]}" "$@"' if env.get("NATIVE_PROGRAM") else f'"{java}/bin/java" -XX:+IgnoreUnrecognizedVMOptions "$@" -cp "{class_path}" tandoor.Native'
    note = f'echo $$ >> "{tmp}/$(basename "$0").started"; '
    programs = {
        "off": "off",
        "good": native_program.script(tmp / "good", note + f'tee -a "{tmp}/good.asked" | ' + run),
        # Cannot run at all, says no to everything but ping, dies while it works.
        "broken": native_program.script(tmp / "broken", note + "exit 1"),
        "refuses": native_program.script(tmp / "refuses", note + r"""while read -r _ id && read -r _ step; do while read -r line && [ -n "$line" ]; do :; done
            [ "$step" = ping ] && ok=true || ok=false; printf 'id\t%s\nok\t%s\nlog\te: no\n\n' "$id" $ok; done"""),
        "dies": native_program.script(tmp / "dies", note + r"""read -r _ id; read -r _ step; read -r _; printf 'id\t%s\nok\ttrue\n\n' "$id"; read -r _; exit 9"""),
    }
    listed = {r["type"] for r in native_program.records(native_program.on_disk(project, "d8"))["reflection"]}
    assert "com.android.tools.r8.metadata.R8BuildMetadata" in listed and len(listed) > 30, listed
    made = {}

    def build(name, variant):
        made[name, variant] = native_program.clean_build(project, programs[name], tmp / f"{name}-{variant}", variant, [":app"], TANDOOR_THREADS="2", TANDOOR_HEAP="2g")

    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda x: build(*x), [*((n, "release") for n in programs), *((n, "debug") for n in ("off", "good", "dies"))]))
    for (name, variant), files in made.items():
        native_program.compare(made["off", variant], files, f"{name} {variant}")
    asked = (tmp / "good.asked").read_text()
    for step in ("dex", "shrink"):
        assert f"step\t{step}\n" in asked, step
    for name in ("good", "broken", "refuses", "dies"):
        assert (tmp / f"{name}.started").is_file(), name
    print("D8 and R8 as a program: same files, and Java took over from three broken ones.")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="tandoor-native-") as folder:
        check(Path(folder).resolve())
