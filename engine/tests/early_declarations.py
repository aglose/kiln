#!/usr/bin/env python3
"""A module with only Compose resources gives the modules above it its declarations before its classes, in clean builds.

Everything that comes out must be the same as without that, also if those declarations were ever wrong. TANDOOR_THREADS=1
builds in the usual order.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from kmp import TANDOOR, write

EARLY = "declarations before code"
RESTORED = "restored from the action cache"
STRINGS = "".join(f'<string name="s{i}">Text {i}</string>' for i in range(230))


def fixture(root):
    write(root, "tandoor.xdl", 'project { name "early", tools { kotlin "2.5.0" } }')
    write(root, "res/tandoor.xdl", """kmpLibrary {
  android { namespace "sample.res", compileSdk 36, minSdk 28 }
  compose {}
  composeResources { packageOfResClass "sample.res", nameOfResClass "Res", publicResClass true }
  commonMain {
    api ["org.jetbrains.compose.components:components-resources:1.13.0"]
    implementation ["org.jetbrains.compose.runtime:runtime:1.13.0"]
  }
}""")
    write(root, "res/src/commonMain/composeResources/values/strings.xml", f"""<resources>{STRINGS}
  <plurals name="items"><item quantity="one">One</item><item quantity="other">Many</item></plurals>
  <string-array name="colors"><item>Red</item><item>Blue</item></string-array>
</resources>""")
    write(root, "res/src/commonMain/composeResources/values-de/strings.xml", '<resources><string name="s1">Hallo</string></resources>')
    write(root, "res/src/commonMain/composeResources/drawable/badge.svg", '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>')
    write(root, "ui/tandoor.xdl", """kmpLibrary {
  android { namespace "sample.ui", compileSdk 36, minSdk 28 }
  compose {}
  commonMain {
    api [:projects.res]
    implementation ["org.jetbrains.compose.runtime:runtime:1.13.0"]
  }
}""")
    write(root, "ui/src/commonMain/kotlin/Labels.kt", """package sample.ui
import androidx.compose.runtime.*
import org.jetbrains.compose.resources.*
import sample.res.*
data class Label(val of: StringResource, val many: PluralStringResource = Res.plurals.items)
@Composable fun title(label: Label = Label(Res.string.s1)): String = stringResource(label.of) + stringResource(Res.string.s229)
fun every() = Res.allStringResources.size + Res.allDrawableResources.size + Res.array.colors.hashCode() + Res.drawable.badge.hashCode()
""")
    write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 28
  targetSdk 36
  dependencies { implementation [:projects.ui] }
}""")
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, "app/src/main/kotlin/Use.kt", "package sample.app\nimport sample.res.*\nfun use() = sample.ui.every() + Res.string.s2.hashCode()\n")


def build(root, *flags, threads="4", test="", ok=True, clean=True, cache=None):
    if clean:
        shutil.rmtree(root / ".tandoor", ignore_errors=True)
    env = dict(os.environ, TANDOOR_THREADS=threads, TANDOOR_TEST_DECLARATIONS=test)
    if cache:
        env.update(TANDOOR_CACHE="on", TANDOOR_STORE=cache)
    proc = subprocess.run([TANDOOR, "build", ":app", "--locked", "--json", *flags], cwd=root, env=env, text=True, capture_output=True)
    data = json.loads(proc.stdout)
    failed = [(f["step"], [e["message"][:600] for e in f["errors"][:2]]) for f in data.get("failed", ())]
    assert data["ok"] == ok == (proc.returncode == 0), (failed, data.get("errors"), proc.stderr[-1000:])
    if not ok:
        return data
    out = next(p for p in (root / ".tandoor").rglob("abi.jar"))
    # The signed file has everything: dex, resources and assets. A build with nothing to do has no warnings.
    return {s["step"]: s["why"] for s in data["steps"]}, (root / data["apk"]).read_bytes(), out.read_bytes(), data.get("warnings")


def main(root):
    fixture(root)
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    steps, *usual = build(root, "--once", threads="1")
    assert steps[":res declarations"] != EARLY and ":res declarations check" not in steps, steps

    steps, *early = build(root, "--once", "--offline")
    assert steps[":res declarations"] and ":res kotlin" in steps, steps
    assert early == usual, "early declarations changed the result"
    assert not list((root / ".tandoor").rglob("early")), "sources without values were left behind"
    steps, *again = build(root, "--once", "--offline", clean=False)
    assert again[:2] == usual[:2] and not steps, steps
    print("  same bytes with declarations first, and nothing to do after")

    # Classes from a build without this step come back before anything is compiled.
    downloads = Path(os.environ.get("TANDOOR_STORE", Path.home() / ".cache/tandoor")) / "files"
    for first in ("1", "4"):
        with TemporaryDirectory(prefix="tandoor-early-store-") as store:
            os.symlink(downloads.resolve(), Path(store) / "files")
            build(root, "--once", "--offline", threads=first, cache=store)
            steps, *cached = build(root, "--once", "--offline", cache=store)
            assert cached == usual, "restored"
            assert steps[":res kotlin"] == RESTORED and steps[":res declarations"] != EARLY, steps
    print("  no declarations first where the classes can be restored")

    for test in ("extra", "missing", "broken"):
        _, *repaired = build(root, "--once", "--offline", test=test)
        assert repaired == usual, test
        steps, *again = build(root, "--once", "--offline", clean=False)
        assert again[:2] == usual[:2] and not steps, (test, steps)
        print("  same bytes after wrong declarations:", test)

    use = root / "ui/src/commonMain/kotlin/Labels.kt"
    text = use.read_text()
    use.write_text(text + "val wrong = Res.string.not_there\n")
    data = build(root, "--once", "--offline", ok=False)
    errors = json.dumps(data["failed"])
    assert errors.count("not_there") and [f["step"] for f in data["failed"]] == [":ui kotlin"], data
    use.write_text(text)
    _, *fixed = build(root, "--once", "--offline", clean=False)
    assert fixed[:2] == usual[:2], "after an error"
    print("  an error above is reported, and repaired")

    # Edits after an early build, as in a checkout that keeps its outputs.
    strings = root / "res/src/commonMain/composeResources/values/strings.xml"
    before = strings.read_text()
    for name, after in {"text": before.replace("Text 7<", "Other<"), "new accessor": before.replace("</resources>", '<string name="new">N</string></resources>')}.items():
        strings.write_text(after)
        _, *edited = build(root, "--offline", clean=False)
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        _, *clean = build(root, "--once", "--offline")
        assert edited[:2] == clean[:2], name
        print("  same bytes after an edit:", name)


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory(prefix="tandoor-early-") as tmp:
        root = Path(tmp).resolve()
        try:
            main(root)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=root)
    print("Early declarations passed")
