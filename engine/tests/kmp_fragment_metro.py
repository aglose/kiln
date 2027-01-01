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
    service = write(common, "Service.kt", '''package example
import androidx.compose.runtime.Composable
import dev.zacsweers.metro.Inject
enum class Mode { First, Second }
@Inject class Extra0
@Inject class Service {
    private val prefix = "service"
    fun label(mode: Mode): String { return prefix + mode }
}
@Composable fun Widget(content: @Composable () -> Unit) { content() }
''')
    write(common, "ServiceReader.kt", """package example
import androidx.compose.runtime.Composable
fun use(service: Service): String = service.label(Mode.First)
@Composable fun Page(service: Service) { Widget { service.label(Mode.Second) } }
""")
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
        return why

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
    # Bodies in a file with imports, an injected class and a composable.
    def edit(old, new, partial):
        text = service.read_text()
        assert text.count(old) == 1, old
        service.write_text(text.replace(old, new))
        compare(partial)

    edit("return prefix + mode", 'return listOf(mode).joinToString { if (it == Mode.First) return@joinToString "${prefix}!"; "$it" }', True)
    edit("{ content() }", "{ content(); androidx.compose.runtime.remember { Mode.First } }", True)
    # The first `when` over an enum adds a class, which changes its owner.
    branch = "if (when (mode) { Mode.First -> 1; else -> 2 } == 2) "
    edit("return listOf(mode)", branch + 'return "second"\n        return listOf(mode)', False)
    edit("    fun label", "    private fun hidden(text: String): String { return text }\n    fun label", True)
    edit('return "second"', 'return hidden("second")', True)
    # Each rejected trial leaves its whole result in the action cache. An
    # undo that Kotlin cannot compile alone is restored from there.
    before = service.read_text()
    without = before.replace(branch + 'return hidden("second")\n        ', "")
    assert without != before
    service.write_text(without)
    compare(False)
    service.write_text(before)
    compare(False)
    edit('return hidden("second")', 'return hidden("2")', True)
    service.write_text(without)
    assert compare(False) == "restored from the action cache"
    edit("    fun label", "    private fun last(): Int { return 1 }\n    fun label", False)
    # Another ABI, initializer or constructor affects callers or the graph.
    edit("mode: Mode): String {", 'mode: Mode, suffix: String = ""): String {', False)
    edit('prefix = "service"', 'prefix = "other"', False)
    edit("class Service {", "class Service(private val extra: Extra0) {", False)
    # Common code must not see declarations left by the platform sources.
    write(root, "shared/src/androidMain/kotlin/Only.kt", "package example\nfun androidOnly(): Int = 1\n")
    compare(False)
    legal = service.read_text()
    service.write_text(legal.replace("{ content();", "{ content(); androidOnly();"))
    os.environ.update(TANDOOR_OUT=str(warm), TANDOOR_CACHE="on")
    assert subprocess.run([TANDOOR, "build", ":app", "--locked", "--offline"], cwd=root, capture_output=True).returncode
    service.write_text(legal)
    build(warm)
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
