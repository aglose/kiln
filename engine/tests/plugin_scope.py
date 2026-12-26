"""Compiler plugins apply only to the requested compilation in a warm worker."""
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import KILN, kiln, write


def compiler_loads(root):
    # Count compiler definitions across every worker process. A fresh worker
    # between calls would also mask an isolation bug.
    return sum(path.read_bytes().count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:")
               for path in (root / ".kiln").glob("compiler-*.log"))


def bundled(root):
    write(root, "kiln.xdl", 'project { name "pool", tools { kotlin "2.5.0" } }')
    sources = {}
    for name, plugin in (("enabled", "serialization {}"), ("disabled", "")):
        write(root, f"{name}/kiln.xdl", f'''kmpLibrary {{
  jvm {{ java 21 }}
  {plugin}
  commonMain {{ implementation ["org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0"] }}
}}''')
        sources[name] = write(root, f"{name}/src/commonMain/kotlin/Model.kt", """package sample
@kotlinx.serialization.Serializable data class Model(val i: Int)
""")
    subprocess.run([KILN, "lock"], cwd=root, check=True)

    def build(name, offline=True):
        flags = ["--offline"] if offline else []
        result = kiln(root, "build", ":" + name, "--target", "jvm", "--locked", *flags)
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
    subprocess.run([KILN, "stop"], cwd=root, check=True)
    assert compiler_loads(root) == 1, "bundled plugin switches loaded multiple compilers"
    shutil.rmtree(root / ".kiln")
    assert plain == build("disabled")
    assert edited == build("enabled")
    print("Bundled plugin switches matched clean JARs in reverse order.")


def check(root):
    write(root, "kiln.xdl", 'project { name "scope", tools { kotlin "2.5.0" } }')
    config = write(root, "lib/kiln.xdl", '''kmpLibrary {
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
    subprocess.run([KILN, "lock"], cwd=root, check=True)
    test = ["test", ":lib", "--target", "jvm", "--locked"]
    assert kiln(root, *test)["passed"] == 1
    assert compiler_loads(root) == 2, "custom test plugin must have its own compiler"
    before = config.read_text()
    config.write_text(before.replace("testsOnly true", "testsOnly false"))
    assert kiln(root, *test, "--offline", ok=False)["failed"] == 1
    config.write_text(before)
    assert kiln(root, *test, "--offline")["passed"] == 1
    print("Compiler plugin test scope and scope changes passed.")


if __name__ == "__main__":
    os.environ["KILN_CACHE"] = "off"
    os.environ.pop("KILN_OUT", None)
    os.environ.pop("CI", None)  # Keep the same worker across module switches.
    os.environ["KILN_JAVA_OPTIONS"] = (os.environ.get("KILN_JAVA_OPTIONS", "") +
                                      " -Xlog:class+load=info:file=.kiln/compiler-%p.log")
    for test in (bundled, check):
        with TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            try:
                test(root)
            finally:
                subprocess.run([KILN, "stop"], cwd=root)
