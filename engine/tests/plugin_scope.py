"""A unit-test compiler plugin must not change production classes."""
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from kmp import KILN, kiln, write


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
    before = config.read_text()
    config.write_text(before.replace("testsOnly true", "testsOnly false"))
    assert kiln(root, *test, "--offline", ok=False)["failed"] == 1
    config.write_text(before)
    assert kiln(root, *test, "--offline")["passed"] == 1
    print("Compiler plugin test scope and scope changes passed.")


if __name__ == "__main__":
    os.environ["KILN_CACHE"] = "off"
    os.environ.pop("KILN_OUT", None)
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        try:
            check(root)
        finally:
            subprocess.run([KILN, "stop"], cwd=root)
