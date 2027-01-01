"""Verify ordinary common-source edits alongside a live Android Metro graph."""
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory

from kmp import TANDOOR, tandoor, write
from kmp_shared import fixture


def check(root):
    common = fixture(root, 1).parent
    config = root / "shared/tandoor.xdl"
    write(root, "leaf/tandoor.xdl", """kmpLibrary {
  jvm { java 21 }
  android { namespace "sample.leaf", compileSdk 36, minSdk 28 }
}""")
    leaf = write(root, "leaf/src/commonMain/kotlin/Leaf.kt", "package leaf\nfun original() = 1\n")
    config.write_text(config.read_text().replace("implementation [", "implementation [:projects.leaf,")
                      .replace("  commonMain {", """  customSourceSets [
    sharedMain: { dependsOn ["commonMain"] },
  ]
  androidMain { dependsOn ["sharedMain"] }
  commonMain {"""))
    write(root, "shared/src/sharedMain/kotlin/Bridge.kt", 'package sample\nfun bridge() = platform()\n')
    write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 28
  targetSdk 36
  dependencies { implementation [:projects.shared] }
}""")
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    # A restored action has no IC graph. Force a fresh initial compilation.
    write(common, "Witness.kt", f'package example\nfun number(): Int = 42 // {os.urandom(8).hex()}\n')
    write(common, "Another.kt", 'package example\nfun flag(): Boolean = true\n')
    edited = write(common, "Format.kt", '''package example
private fun format(input: String): String {
    var value = input
    return value
}
fun read(input: String): String = format(input)
''')
    decorated = write(common, "Decorated.kt", 'package example\n@Suppress("unused")\npublic fun decorated(): Int = 1\n')
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    warm, clean = root / ".tandoor", root / ".control"

    def build(out, initial=False):
        if out == clean and out.exists():
            shutil.rmtree(out)
        os.environ.update(TANDOOR_OUT=str(out), TANDOOR_CACHE="on" if out == warm else "off")
        report = tandoor(root, "build", ":app", "--locked", *([] if initial else ["--offline"]))
        step, = [s for s in report["steps"] if s["step"] == ":shared kotlin"]
        print(step["why"], flush=True)
        shared = out / "debug/shared"
        files = {f.relative_to(shared): f.read_bytes() for f in (shared / "kotlin").rglob("*") if f.is_file()}
        assert report["signed"] and files
        return step["why"], (files, (shared / "names").read_bytes(), Path(report["apk"]).read_bytes())

    def compare(partial):
        why, actual = build(warm)
        _, expected = build(clean)
        assert actual[0] == expected[0], "class or module metadata mismatch"
        assert actual[1] == expected[1], "lookup mismatch"
        assert actual[2] == expected[2], "signed APK mismatch"
        assert (", verified Metro fragment" in why) == partial, why

    build(warm, initial=True)
    edited.write_text(edited.read_text().replace("return value", "val trimmed = value.trim()\n    return trimmed"))
    compare(True)
    edited.write_text(edited.read_text() + '\nfun extra(input: String): String = input.trim() + "!"\n')
    compare(True)
    decorated.write_text(decorated.read_text().replace("= 1", "= 2"))
    compare(True)
    decorated.write_text(decorated.read_text() + '@Suppress("unused")\npublic fun added(): Int = 3\n')
    compare(True)
    # An unread package addition advances the dependency record. Kotlin
    # must still consume that snapshot on the next common-source edit.
    leaf.write_text(leaf.read_text() + "fun unrelated() = 2\n")
    os.environ.update(TANDOOR_OUT=str(warm), TANDOOR_CACHE="on")
    skipped = tandoor(root, "build", ":app", "--locked", "--offline")
    assert not any(s["step"] == ":shared kotlin" for s in skipped["steps"])
    edited.write_text(edited.read_text().replace("return trimmed", 'return trimmed + "!"'))
    compare(True)
    # The signature of a dependency with exactly one ordinary reader compiles
    # that reader. Its own callers see no change.
    leaf.write_text(leaf.read_text() + 'fun label(option: Int? = null): String = "label" + option\n')
    reader = write(common, "Reads.kt", 'package example\npublic fun reads(): String = "reads" + leaf.label()\n')
    compare(False)
    for kind in ("Long", "Double"):
        leaf.write_text(re.sub(r"option: \w+", f"option: {kind}", leaf.read_text()))
        compare(True)
    # The body of an edit still goes through after such a change, and the reverse.
    reader.write_text(reader.read_text().replace('"reads"', '"read"'))
    compare(True)
    leaf.write_text(leaf.read_text().replace("option: Double", "option: Short"))
    compare(True)
    # An inferred type follows the dependency, so that reader is not ordinary.
    write(common, "Types.kt", "package example\npublic fun kind() = leaf.original()\n")
    compare(False)
    leaf.write_text(leaf.read_text().replace("original() = 1", "original() = 1L"))
    compare(False)
    # Edits on both sides, a second reader and a platform reader stay whole.
    leaf.write_text(leaf.read_text().replace("option: Short", "option: Byte"))
    reader.write_text(reader.read_text().replace('"read"', '"both"'))
    compare(False)
    second = write(common, "Second.kt", 'package example\npublic fun second(): String = leaf.label()\n')
    compare(False)
    leaf.write_text(leaf.read_text().replace("option: Byte", "option: Float"))
    compare(False)
    second.unlink()
    platform = root / "shared/src/androidMain/kotlin/Platform.kt"
    platform.write_text(platform.read_text() + "fun native(): String = leaf.label()\n")
    compare(False)
    leaf.write_text(leaf.read_text().replace("option: Float", "option: Int"))
    compare(False)
    # So does a dependency that changes a class.
    leaf.write_text(leaf.read_text() + "class Added\n")
    write(common, "Types.kt", "package example\npublic fun kind() = leaf.Added().toString()\n")
    compare(False)
    leaf.write_text(leaf.read_text().replace("class Added", "class Added(val n: Int = 0)"))
    compare(False)
    # Changing a name with a known reader must rebuild that reader too.
    write(common, "Caller.kt", 'package example\nfun caller() = extra("test")\n')
    compare(False)
    edited.write_text(edited.read_text().replace("fun extra(input: String)", "fun extra(input: String, suffix: String = \"\")"))
    compare(False)
    edited.write_text(edited.read_text() + '\n@dev.zacsweers.metro.Inject class Extra\n')
    compare(False)


if __name__ == "__main__":
    with TemporaryDirectory(prefix="fragment-metro-") as tmp:
        project = Path(tmp).resolve()
        try:
            check(project)
        finally:
            for folder in (".tandoor", ".control"):
                subprocess.run([TANDOOR, "stop"], cwd=project, env=dict(os.environ, TANDOOR_OUT=str(project / folder)))
