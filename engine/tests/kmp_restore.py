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


def check(root, target):
    tag = os.urandom(6).hex()
    # An unused public addition in :leaf changes the classpath snapshot, so
    # the second restore requires lookup-based reuse in an Android debug build.
    lookup = target == "android"
    config = 'android { namespace "sample.lib", compileSdk 36, minSdk 28 }' if lookup else 'jvm { java 21 }'
    tools = 'kotlin "2.5.0"'
    write(root, "tandoor.xdl", f'project {{ name "restore", tools {{ {tools} }} }}')
    write(root, "lib/tandoor.xdl", f'kmpLibrary {{ {config}, commonMain {{ implementation [:projects.leaf] }} }}')
    write(root, "leaf/tandoor.xdl", f'kmpLibrary {{ {config.replace("sample.lib", "sample.leaf")} }}')
    leaf = write(root, "leaf/src/commonMain/kotlin/Leaf.kt", 'package leaf\nfun text() = "leaf"')
    common = write(root, "lib/src/commonMain/kotlin/Common.kt", f'package demo\nfun common() = leaf.text() // {tag}')
    src = root / f"lib/src/{target}Main/kotlin"
    declaration = 'package demo\nfun value() = '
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
    def report_diff(label, actual, reference):
        print(label, "classes", actual[0] == reference[0], "lookups", actual[1] == reference[1],
              "warnings", actual[2] == reference[2], "artifact", actual[3] == reference[3], flush=True)
        if actual[0] != reference[0]:
            print([str(k) for k in actual[0].keys() | reference[0].keys() if actual[0].get(k) != reference[0].get(k)])
        if actual[2] != reference[2]:
            for name, group, other in [("warm", actual, reference), ("reference", reference, actual)]:
                print(name, len(group[2]), "warnings")
                for w in group[2]:
                    if w not in other[2]:
                        print(name, str(w)[:600])
        return actual == reference

    report_diff("restored vs baseline", restored, baseline)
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
        return report_diff(label, actual, clean)
    # Compare each revision with exactly the same :leaf as the warm build.
    c = compare_clean("changed return type", result)
    edit.write_text(declaration + "common()")
    a = compare_clean("restored caller", restored)
    assert c and a


if __name__ == "__main__":
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(key, None)
    for name in sys.argv[1:] or ("jvm", "android"):
        with TemporaryDirectory() as folder:
            project = Path(folder).resolve()
            try:
                check(project, name)
            finally:
                subprocess.run([TANDOOR, "stop"], cwd=project, check=True)
