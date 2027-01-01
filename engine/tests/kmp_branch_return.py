#!/usr/bin/env python3
"""Leave a branch and come back. Every result must equal a clean build of the same sources."""
import os
from pathlib import Path
import random
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write

RESTORED = "restored previous Kotlin outputs"
MAIN = {
    "base/src/commonMain/kotlin/Base.kt": 'package base\nfun base(n: Int = 1): String = "base" + n\n',
    "shared/src/commonMain/kotlin/Zone.kt": 'package sample\nfun zone(): String = "one"\n',
    "shared/src/commonMain/kotlin/Title.kt": "package sample\nfun title(a: Int = 1): String = zone() + a\n",
    "shared/src/commonMain/kotlin/Uses.kt": "package sample\nfun uses(): String = title() + base.base()\n",
    "shared/src/commonMain/kotlin/Old.kt": "package sample\nclass Old { fun name() = title() }\n",
}
BASE, ZONE, TITLE, USES, OLD = MAIN
NEW = "shared/src/commonMain/kotlin/New.kt"


def state(**changes):
    """MAIN with other text, or without the files whose text is None."""
    paths = dict(base=BASE, zone=ZONE, title=TITLE, uses=USES, old=OLD, new=NEW)
    files = dict(MAIN, **{paths[name]: text for name, text in changes.items()})
    return {path: text for path, text in files.items() if text is not None}


def zone(text):
    return f'package sample\nfun zone(): String = "{text}"\n'


LONG = "package sample\nfun title(a: Long = 1, b: Int = 2): String = zone() + a + b\n"
# Another body, another signature, one file more and one less.
BRANCH = state(zone=zone("branch"), title=LONG, old=None, new="package sample\nclass New : Any() { val t = title() }\n")
STATES = dict(
    main=MAIN,
    edit=state(zone=zone("edited")),
    after=state(zone=zone("after")),
    signature=state(title=LONG),
    branch=BRANCH,
    branch_edit={**BRANCH, ZONE: zone("branch edit")},
    added=state(new="package sample\nfun added() = zone()\n"),
    deleted=state(old=None),
    dependency=state(base='package base\nfun base(n: Long = 1): String = "base" + n\n'),
    dependency_branch={**BRANCH, BASE: 'package base\nfun base(n: Long = 1): String = "base" + n\n'},
)


class Checkout:
    def __init__(self, root, serialization):
        self.root = root
        self.files = {}
        write(root, "tandoor.xdl", 'project { name "branches", tools { kotlin "2.5.0" } }')
        for module, dependency in (("base", ""), ("shared", "implementation [:projects.base]")):
            write(root, f"{module}/tandoor.xdl", f'''kmpLibrary {{
  jvm {{ java 21 }}
  {"serialization {}" if serialization else ""}
  commonMain {{ {dependency} }}
}}''')
        self.switch(MAIN)

    def switch(self, files):
        for path in self.files.keys() - files.keys():
            (self.root / path).unlink()
        for path, text in files.items():
            if self.files.get(path) != text:
                write(self.root, path, text)
        self.files = files

    def build(self, files, ok=True):
        """Classes of both modules, and why Kotlin ran for :shared."""
        self.switch(files)
        report = tandoor(self.root, "build", ":shared", "--target", "jvm", "--locked", "--offline", ok=ok)
        if not ok:
            return None
        why = next((s["why"] for s in report.get("steps", []) if s["step"] == ":shared kotlin"), None)
        with ZipFile(self.root / report["jar"]) as z:
            classes = {name: z.read(name) for name in z.namelist()}
        folder = self.root / ".tandoor/main/base/kotlin"
        classes |= {f"base/{f.relative_to(folder)}": f.read_bytes() for f in folder.rglob("*.class")}
        return classes, why

    def stop(self):
        subprocess.run([TANDOOR, "stop"], cwd=self.root, check=True)


def check(temp, serialization, walk):
    kind = "whole" if serialization else "incremental"
    work, clean = (Checkout(temp / kind / name, serialization) for name in ("work", "clean"))
    subprocess.run([TANDOOR, "lock"], cwd=work.root, check=True)
    shutil.copy(work.root / "tandoor.lock", clean.root)
    expected = {}

    def step(name, restored=None):
        if name not in expected:
            shutil.rmtree(clean.root / ".tandoor", ignore_errors=True)
            expected[name], why = clean.build(STATES[name])
            assert why and why != RESTORED, why
        classes, why = work.build(STATES[name])
        different = sorted(k for k in classes.keys() | expected[name].keys() if classes.get(k) != expected[name].get(k))
        assert not different, (kind, name, why, different)
        assert restored is None or (why == RESTORED) == restored, (kind, name, why)

    try:
        step("main", False)
        step("branch", False)
        step("main", True)
        step("branch", True)
        step("main", True)
        # The state that came back must be good for the next edit, and for the way back from it.
        step("edit", False)
        step("branch", True)
        step("branch_edit", False)
        # The history has no results of partial multiplatform compiles.
        step("edit", serialization)
        step("after", False)
        step("signature", False)
        step("main", True)
        for name in ("added", "deleted"):
            step(name, False)
            step("main", True)
            step(name, True)
            step("main", True)
        # The same sources of :shared with another dependency are another state.
        step("branch")
        step("dependency_branch", False)
        step("dependency", False)
        step("main")
        step("dependency", True)
        step("dependency_branch", True)
        # A branch that does not compile leaves no state, and harms none.
        broken = {**STATES["branch"], USES: "package sample\nfun uses(): String = missing()\n"}
        step("main")
        work.build(broken, ok=False)
        step("main")
        step("after")
        # What a killed compiler left is not trusted.
        step("branch")
        (work.root / ".tandoor/main/shared/compiling").touch()
        step("main", False)
        # The history ends with the server.
        step("branch")
        work.stop()
        step("main", False)
        step("branch", False)
        step("main", True)
        step("edit", False)
        source = random.Random(1)
        for _ in range(walk):
            step(source.choice(list(STATES)))
        print(f"{kind}: branch return matched clean builds of {len(expected)} states.", flush=True)
    finally:
        work.stop()
        clean.stop()


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    for key in ("CI", "TANDOOR_OUT"):
        os.environ.pop(key, None)
    with TemporaryDirectory(prefix="tandoor-kmp-branch-") as temp:
        for serialization in (True, False):
            check(Path(temp).resolve(), serialization, int(sys.argv[1]) if len(sys.argv) > 1 else 10)
