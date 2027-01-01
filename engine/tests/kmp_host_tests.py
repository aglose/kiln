"""Common-only KMP tests use the whole compiler, including after a platform build."""
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from unittest.mock import patch

from kmp import TANDOOR, tandoor, write


def check(root, target):
    platform = "jvmTest" if target == "jvm" else "androidUnitTest"
    config = 'jvm { java 21 }' if target == "jvm" else 'android { namespace "demo.lib", compileSdk 36, minSdk 28 }'
    write(root, "tandoor.xdl", 'project { name "host", tools { kotlin "2.5.0" } }')
    write(root, "lib/tandoor.xdl", f'''kmpLibrary {{
  {config}
  compose {{}}
  serialization {{}}
  commonMain {{
    implementation [
      "org.jetbrains.compose.runtime:runtime:1.13.0",
      "org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0",
    ]
  }}
  commonTest {{ implementation ["org.jetbrains.kotlin:kotlin-test"] }}
}}''')
    source = write(root, "lib/src/commonMain/kotlin/Library.kt", '''package demo
@Suppress("NOTHING_TO_INLINE") internal inline fun prefix() = "A"
@Deprecated("use replacement") internal fun value() = "42"
''')
    test = write(root, "lib/src/commonTest/kotlin/Common.kt", f'''package demo
import kotlin.test.*
fun readValue() = prefix() + value()
class Common {{ @Test fun readsFriend() {{ assertEquals("A42", readValue()) }} }}
// {os.urandom(8).hex()}
''')
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    out = root / ".tandoor"

    def run(*flags, ok=True, only=True):
        args = ("--only", "demo.Common") if only else ()
        result = tandoor(root, "test", ":lib", "--target", target, "--locked", *args, *flags, ok=ok)
        if ok:
            assert (result["passed"], result["skipped"], result["failed"]) == (1 if only else 2, 0, 0), result
        return result

    def output(at, report):
        folder, = [p.parent for p in at.rglob("names") if (p.parent / "kotlin/demo/Common.class").exists()]
        files = {p.relative_to(folder): p.read_bytes() for p in (folder / "kotlin").rglob("*") if p.is_file()}
        return folder / "ic", (files, (folder / "names").read_bytes(), report["warnings"])

    first = run()
    ic, baseline = output(out, first)
    assert not ic.exists() and any("use replacement" in w["message"] for w in first["warnings"]), first
    original = test.read_text()
    run("--offline")
    # Adding platform tests switches back to JVM IC. Only the platform
    # source can see the platform-only function.
    other = write(root, f"lib/src/{platform}/kotlin/Platform.kt", '''package demo
fun platformOnly() = "A42"
class Platform { @kotlin.test.Test fun local() { check(readValue() == platformOnly()) } }
''')
    run("--offline", only=False)
    assert (ic / "last-build.bin").is_file()
    test.write_text(original.replace('"A42"', 'platformOnly()'))
    assert "platformOnly" in str(run("--offline", ok=False)["broken"])
    test.write_text(original + "\nfun another() = 1\n")
    run("--offline", only=False)
    # Restore the original filtered test after an unrelated graph, even
    # when its files are damaged. No prior graph may accompany a cache hit.
    (ic / "last-build.bin").write_bytes(b"damaged")
    other.unlink()
    test.write_text(original)
    assert output(out, run("--offline"))[1] == baseline
    assert not ic.exists()
    state, = out.glob("*/state.json")
    record, = [v for k, v in json.loads(state.read_text())["steps"].items() if k.endswith("@test kotlin")]
    assert not record.get("compiled") and not record.get("gives")

    # Inline and inferred-type changes in the friend module must be visible
    # without changing the caller. Check the failing assertion, then recovery.
    source.write_text(source.read_text().replace('"A"', '"B"').replace('"42"', '42'))
    failed = run("--offline", ok=False)
    # JUnit 4 brackets the changed substring in a string comparison.
    assert failed["failed"] == 1 and "but was:<[B]42>" in failed["failures"][0]["message"], failed
    test.write_text(original.replace('"A42"', '"B42"'))
    edited = output(out, run("--offline"))[1]
    assert edited[0] != baseline[0] and not ic.exists()
    with TemporaryDirectory() as clean, patch.dict(os.environ, TANDOOR_CACHE="off", TANDOOR_OUT=clean):
        assert output(Path(clean), run("--offline", "--once"))[1] == edited
    print(target, "host test visibility, IC transitions and clean parity passed")


if __name__ == "__main__":
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(key, None)
    os.environ["TANDOOR_CACHE"] = "on"
    for name in ("jvm", "android"):
        with TemporaryDirectory() as tmp:
            project = Path(tmp).resolve()
            try:
                check(project, name)
            finally:
                subprocess.run([TANDOOR, "stop"], cwd=project, check=True)
