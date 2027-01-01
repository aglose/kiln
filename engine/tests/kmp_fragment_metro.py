"""Verify ordinary common-source edits alongside a live Android Metro graph."""
import os
from pathlib import Path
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
  metro { version "1.6.1" }
  dependencies { implementation [:projects.shared] }
  testDependencies { unit { implementation ["junit:junit:4.13.2"] } }
}""")
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    main = write(root, "app/src/main/kotlin/Main.kt", 'package sample.app\nfun main(): String = "first"\n')
    write(root, "app/src/test/kotlin/MainTest.kt", f'''package sample.app
class MainTest {{ @org.junit.Test fun run() {{ check(main() != "{os.urandom(8).hex()}") }} }}
''')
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
    # Changing a name with a known reader must rebuild that reader too.
    write(common, "Caller.kt", 'package example\nfun caller() = extra("test")\n')
    compare(False)
    edited.write_text(edited.read_text().replace("fun extra(input: String)", "fun extra(input: String, suffix: String = \"\")"))
    compare(False)
    edited.write_text(edited.read_text() + '\n@dev.zacsweers.metro.Inject class Extra\n')
    compare(False)

    # An edit without Metro, one with it and the app's host tests all use
    # the same warm compiler. Loading either again runs its code cold.
    os.environ.update(TANDOOR_OUT=str(warm), TANDOOR_CACHE="on")
    main.write_text(main.read_text().replace("first", os.urandom(8).hex()))
    leaf.write_text(leaf.read_text() + f'fun another() = "{os.urandom(8).hex()}"\n')
    report = tandoor(root, "build", ":app", "--locked", "--offline")
    assert {":app kotlin", ":leaf kotlin"} <= {s["step"] for s in report["steps"]}, report["steps"]
    assert tandoor(root, "test", ":app", "--locked", "--offline")["passed"] == 1
    jcmd = Path(os.environ["JAVA_HOME"]) / "bin/jcmd"
    pid = (warm / "debug/worker.pid").read_text().strip()
    classes = subprocess.check_output([jcmd, pid, "VM.classloaders", "show-classes", "verbose"], text=True).split()
    for name in ("org.jetbrains.kotlin.cli.jvm.K2JVMCompiler", "dev.zacsweers.metro.compiler.MetroCompilerPluginRegistrar"):
        assert classes.count(name) == 1, (name, classes.count(name))


if __name__ == "__main__":
    with TemporaryDirectory(prefix="fragment-metro-") as tmp:
        project = Path(tmp).resolve()
        try:
            check(project)
        finally:
            for folder in (".tandoor", ".control"):
                subprocess.run([TANDOOR, "stop"], cwd=project, env=dict(os.environ, TANDOOR_OUT=str(project / folder)))
