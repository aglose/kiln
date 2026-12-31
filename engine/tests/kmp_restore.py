"""An action restore brings Kotlin classes and lookups, but no incremental graph."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

from kmp import TANDOOR, tandoor, write


def check(root, target, *, default_builder=False):
    tag = os.urandom(6).hex()
    # An unused public addition in :leaf changes the classpath snapshot, so
    # the second restore requires lookup-based reuse in an Android debug build.
    lookup = target == "android"
    config = 'android { namespace "sample.lib", compileSdk 36, minSdk 28 }' if lookup else 'jvm { java 21 }'
    # Test both the compatible builder and the default, which warns per
    # Kotlin class. The leaf's dex work is skipped on the final edit.
    tools = 'kotlin "2.5.0"' + (', androidBuilder "9.5.3"' if lookup and not default_builder else '')
    write(root, "tandoor.xdl", f'project {{ name "restore", tools {{ {tools} }} }}')
    write(root, "lib/tandoor.xdl", f'kmpLibrary {{ {config}, commonMain {{ implementation [:projects.leaf] }} }}')
    write(root, "leaf/tandoor.xdl", f'kmpLibrary {{ {config.replace("sample.lib", "sample.leaf")} }}')
    leaf = write(root, "leaf/src/commonMain/kotlin/Leaf.kt", 'package leaf\nfun text() = "leaf"')
    common = write(root, "lib/src/commonMain/kotlin/Common.kt", f'package demo\nfun common() = leaf.text() // {tag}')
    src = root / f"lib/src/{target}Main/kotlin"
    declaration = 'package demo\n@Deprecated("use newValue") fun value() = '
    edit = write(src, "Edit.kt", declaration + "common()")
    caller = write(src, "Caller.kt", 'package demo\nfun caller() = value()')
    if lookup:
        write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 28
  targetSdk 36
  dependencies { implementation [:projects.lib] }
}""")
        write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    args = [":app"] if lookup else [":lib", "--target", "jvm"]
    out = root / ".tandoor"

    def build(offline=True):
        report = tandoor(root, "build", *args, "--locked", *(["--offline"] if offline else []))
        step, = [s for s in report["steps"] if s["step"].startswith(":lib") and s["step"].endswith(" kotlin")]
        state, = out.glob("*/state.json")
        record = json.loads(state.read_text())["steps"][step["step"]]
        folder, = [p.parent for p in out.rglob("names") if (p.parent / "kotlin/demo/CallerKt.class").exists()]
        classes = {p.relative_to(folder): p.read_bytes() for p in (folder / "kotlin").rglob("*") if p.is_file()}
        print(target, step["why"], flush=True)
        if lookup:
            assert report["signed"]
        artifact = Path(report["apk" if lookup else "jar"])
        digest = hashlib.sha256(artifact.read_bytes()).hexdigest()
        return step["why"], folder / "ic", record, (classes, (folder / "names").read_bytes(), report["warnings"], digest)

    os.environ["TANDOOR_CACHE"] = "on"
    original, use = common.read_text(), caller.read_text()
    _, ic, first, baseline = build(offline=False)
    assert (ic / "last-build.bin").is_file()
    # B has no caller of value(). Force a whole compile by changing commonMain.
    common.write_text(original + '\nfun extra() = 1')
    caller.write_text('package demo\nfun caller() = common()')
    why, _, _, other = build()
    assert "full compilation for Kotlin Multiplatform" in why and other != baseline
    assert (ic / "last-build.bin").is_file()
    common.write_text(original)
    caller.write_text(use)
    if lookup:
        leaf.write_text(leaf.read_text() + '\nfun unrelated() = 2')
    why, _, record, restored = build()
    assert why == "restored from the action cache", why
    assert restored[0] == baseline[0], "restored classes differ"
    assert restored[1] == baseline[1], "restored lookup bytes differ"
    assert sum("use newValue" in w["message"] for w in restored[2]) == 1, restored[2]

    def snapshots(r):
        return [v["snap"] for _, v in r["saw"]]

    assert (snapshots(first) != snapshots(record)) == lookup
    assert not ic.exists() and not record.get("gives") and not record.get("compiled"), record
    # Only A's graph knows to rewrite CallerKt when the return type changes.
    edit.write_text(declaration + "42")
    why, _, _, result = build()
    assert "full compilation for Kotlin Multiplatform" in why and (ic / "last-build.bin").is_file()
    if target == "jvm":
        probe = write(root, "Check.java", """class Check {
    public static void main(String[] args) {
        Object actual = demo.CallerKt.caller();
        if (!Integer.valueOf(42).equals(actual)) throw new AssertionError(actual);
    }
}""")
        subprocess.run(["java", "-cp", ic.parent / "kotlin", probe], check=True)

    def compare_clean(label, actual):
        subprocess.run([TANDOOR, "stop"], cwd=root, check=True)
        shutil.rmtree(out)
        os.environ["TANDOOR_CACHE"] = "off"
        clean = build()[3]
        assert actual[0] == clean[0], (label, "classes differ")
        assert actual[1] == clean[1], (label, "lookup bytes differ")
        assert actual[2] == clean[2], (label, actual[2], clean[2])
        assert actual[3] == clean[3], (label, actual[3], clean[3])

    # Compare each revision with exactly the same :leaf as the warm build.
    compare_clean("changed return type", result)
    edit.write_text(declaration + "common()")
    compare_clean("restored caller", restored)


if __name__ == "__main__":
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(key, None)
    for name in sys.argv[1:] or ("jvm", "android", "android-default", "dex"):
        with TemporaryDirectory() as folder:
            project = Path(folder).resolve()
            try:
                if name == "dex":
                    from d8_metadata import edits
                    edits(project)
                elif name == "android-default":
                    check(project, "android", default_builder=True)
                else:
                    check(project, name)
            finally:
                subprocess.run([TANDOOR, "stop"], cwd=project, check=True)
