"""Compiler plugins apply only to the requested compilation in a shared worker."""
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR, tandoor, write


def compiler_loads(root):
    # Count compiler definitions across every worker process. A fresh worker
    # between calls would also mask an isolation bug.
    return sum(path.read_bytes().count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:")
               for path in (root / ".tandoor").glob("compiler-*.log"))


def bundled(root):
    write(root, "tandoor.xdl", 'project { name "pool", tools { kotlin "2.5.0" } }')
    sources = {}
    for name, plugin in (("enabled", "serialization {}"), ("disabled", "")):
        write(root, f"{name}/tandoor.xdl", f'''kmpLibrary {{
  jvm {{ java 21 }}
  {plugin}
  commonMain {{ implementation ["org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0"] }}
}}''')
        sources[name] = write(root, f"{name}/src/commonMain/kotlin/Model.kt", """package sample
@kotlinx.serialization.Serializable data class Model(val i: Int)
""")
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)

    def build(name, offline=True):
        flags = ["--offline"] if offline else []
        result = tandoor(root, "build", ":" + name, "--target", "jvm", "--locked", *flags)
        jar = Path(result["jar"])
        with ZipFile(jar) as archive:
            assert "sample/Model.class" in archive.namelist()
            assert ("sample/Model$$serializer.class" in archive.namelist()) == (name == "enabled")
        return jar.read_bytes()

    before = build("enabled", offline=False)
    plain = build("disabled")
    source = sources["enabled"]
    source.write_text(source.read_text().replace("Int", "Long"))
    edited = build("enabled")
    assert edited != before
    subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
    assert compiler_loads(root) == 1, "bundled plugin switches loaded multiple compilers"
    shutil.rmtree(root / ".tandoor")
    assert plain == build("disabled")
    assert edited == build("enabled")
    print("Bundled plugin switches matched clean JARs in reverse order.")


def check(root):
    write(root, "tandoor.xdl", 'project { name "scope", tools { kotlin "2.5.0" } }')
    config = write(root, "lib/tandoor.xdl", '''kmpLibrary {
  jvm { java 21 }
  compilerPlugins [
    {
      id "org.jetbrains.kotlin.allopen"
      dep "org.jetbrains.kotlin:kotlin-allopen-compiler-plugin-embeddable:2.5.0"
      testsOnly true
      options ["annotation=sample.Open"]
    },
  ]
  jvmTest { implementation ["org.jetbrains.kotlin:kotlin-test"] }
}''')
    write(root, "lib/src/commonMain/kotlin/Library.kt", """package sample
annotation class Open
@Open class Library
""")
    write(root, "lib/src/jvmTest/kotlin/Test.kt", """package sample
import kotlin.test.*
import java.lang.reflect.Modifier.isFinal
@Open class Helper
class Check {
    @Test fun scope() {
        assertFalse(isFinal(Helper::class.java.modifiers))
        assertTrue(isFinal(Library::class.java.modifiers))
    }
}
""")
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    test = ["test", ":lib", "--target", "jvm", "--locked"]
    assert tandoor(root, *test)["passed"] == 1
    assert compiler_loads(root) == 2, "custom test plugin must have its own compiler"
    before = config.read_text()
    config.write_text(before.replace("testsOnly true", "testsOnly false"))
    assert tandoor(root, *test, "--offline", ok=False)["failed"] == 1
    config.write_text(before)
    assert tandoor(root, *test, "--offline")["passed"] == 1
    print("Compiler plugin test scope and scope changes passed.")


def cold_build(root):
    """Compare a shared Kotlin 2.4.21 compiler with isolated Metro and plain modules."""
    from hashlib import sha256
    from unittest.mock import patch
    import metro_edits

    graph = metro_edits.project(root, 8)
    metro_edits.edit(root, graph, 0, 0, "Int", "Clock", 0)
    core = root / "core/tandoor.xdl"
    core.write_text(core.read_text().replace("  namespace", "  dependencies { implementation [:projects.plain] }\n  namespace"))
    plain = write(root, "plain/tandoor.xdl", 'androidLibrary { namespace "demo.plain" }')
    source = write(root, "plain/src/main/kotlin/Plain.kt", "package demo.plain\nclass Plain\n")

    app = root / "app/tandoor.xdl"
    app.write_text(app.read_text().replace("debug: { unsigned true }", "debug: { unsigned true }, "
                                         'release: { unsigned true, minify true, keepRules [:androidOptimize, "rules.pro"] }'))
    write(root, "app/rules.pro", "-keep class demo.** { *; }\n")

    def build(threads, eligible=False, variant="debug"):
        out = root / ".tandoor"
        shutil.rmtree(out, ignore_errors=True)
        with patch.dict(os.environ, TANDOOR_HEAP="6g", TANDOOR_THREADS=str(threads)):
            data = tandoor(root, "build", "--once", "--variant", variant)
        settings = data["settings"]
        capacity = settings["cpus"] >= 4 and settings["memoryMiB"] >= 15 * 1024 and settings["stepMemoryMiB"] >= 5200
        assert compiler_loads(root) == (1 if eligible and capacity else 2)
        files = {f.relative_to(out): sha256(f.read_bytes()).digest() for f in out.rglob("*")
                 if f.suffix in (".class", ".kotlin_module", ".dex", ".apk")}
        if variant == "release":
            assert any(s["step"] == ":app shrink" for s in data["steps"])
            mapping = out / variant / "app/mapping.txt"
            files[mapping.relative_to(out)] = sha256(mapping.read_bytes()).digest()
        assert any(f.suffix == ".apk" for f in files)
        return files, data["warnings"]

    tiny = build(4)
    # Cross the size threshold without changing the generated bytecode.
    source.write_text(source.read_text() + "//" + "x" * 270000 + "\n")
    assert build(2) == tiny
    assert build(4, eligible=True) == tiny
    isolated = build(2, variant="release")
    assert build(4, eligible=True, variant="release") == isolated
    plain.write_text('''androidLibrary {
  namespace "demo.plain"
  compilerPlugins [{
    id "org.jetbrains.kotlin.allopen",
    dep "org.jetbrains.kotlin:kotlin-allopen-compiler-plugin-embeddable:2.4.21",
    options ["annotation=demo.plain.Open"]
  }]
}''')
    source.write_text(source.read_text().replace("class Plain", "annotation class Open\n@Open class Plain"))
    isolated = build(2)
    assert isolated != tiny and build(4) == isolated
    print("Cold Metro compiler selection and custom plugin isolation passed.")


if __name__ == "__main__":
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    os.environ.pop("CI", None)  # Keep the same worker across module switches.
    os.environ["TANDOOR_JAVA_OPTIONS"] = (os.environ.get("TANDOOR_JAVA_OPTIONS", "") +
                                      " -Xlog:class+load=info:file=.tandoor/compiler-%p.log")
    for test in (bundled, check, cold_build):
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            try:
                test(root)
            finally:
                subprocess.run([TANDOOR, "stop"], cwd=root)
