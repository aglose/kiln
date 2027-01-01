"""Compare common JVM source IC with a fresh signed Android build after every edit."""
from difflib import unified_diff
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from kmp import TANDOOR, tandoor, write
from kmp_shared import BANNER, fixture


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check(root):
    # Metro requires a separate proof of its module-wide lookups. The
    # original Metro fixture still exercises string edits across restarts.
    banner = fixture(root, 2, metro=False)
    common = banner.parent
    android = root / "shared/src/androidMain/kotlin"
    platform = android / "Platform.kt"
    base = common / "Common.kt"
    write(root, "leaf/tandoor.xdl", """kmpLibrary {
  jvm { java 21 }
  android { namespace "sample.leaf", compileSdk 36, minSdk 28 }
}""")
    shared = root / "shared/tandoor.xdl"
    config = shared.read_text().replace("implementation [", 'implementation [:projects.leaf, "org.jetbrains.compose.components:components-resources:1.13.0",')
    shared.write_text(config.replace("compose {}", 'compose {}\n  composeResources { packageOfResClass "sample.generated.resources" }'))
    resource = write(root, "shared/src/commonMain/composeResources/values/strings.xml",
                     '<resources><string name="title">Title</string></resources>')
    leaf = write(root, "leaf/src/commonMain/kotlin/Leaf.kt", """package leaf
fun value() = 1
fun unrelated() = "initial"
inline fun label(f: (String) -> String) = f("initial")
""")
    write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  minSdk 28
  targetSdk 36
  dependencies { implementation [:projects.shared] }
}""")
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    # Keep the declarations in separate files to exercise IC's dirty set.
    def source(name, text):
        return write(common, name + ".kt", "package sample\n" + text + "\n")

    seed = os.urandom(6).hex()
    run_label = source("Run", f'fun runLabel(): String = "{seed}"')
    # An inline edit without a paired declaration must refresh its consumer.
    inline = source("Inline", "inline fun applyLabel(f: (String) -> String) = f(runLabel())")
    consumer = source("Consumer", "fun consumed() = applyLabel { it.lowercase() }")
    source("Old", '@Deprecated("use runLabel") fun oldLabel(): String = runLabel()')
    source("Dependent", "fun read() = leaf.value()\nfun labelFromLeaf() = leaf.label { it.trim() }")
    typ = source("Value", "fun computed() = 1")
    source("Base", "open class Parent { val x = computed(); open fun show(p: Token) {} }")
    source("Middle", "class Token\nopen class Mid : Parent()")
    source("Child", "class Child : Mid() { val y = computed(); override fun show(p: Token) = super.show(p) }")
    source("Outer", "class Payload\nclass Container(val p: Payload) { class Inner }")
    nested = source("Nested", 'fun nested(p: Container.Inner) = "original"')
    source("Identifier", "class Identifier(val text: String)")
    source("Account", "class Account(val key: Identifier)")
    source("Convert", "fun Account.format() = key.text\nfun String.format() = this")
    overloaded = source("Overloaded", 'fun overloaded() = "original " + "a".format()')
    platform.write_text(platform.read_text() + '\nfun androidOnly(): String = "platform"\n')
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    os.environ["TANDOOR_CACHE"] = "on"
    builds = root / ".tandoor"
    # Equal-length output paths let us compare the complete binary lookup
    # index, including path lengths and sorted rows for generated sources.
    reference = root / ".control"

    def diagnostics(report):
        # The fresh server uses a different output root. D8 embeds this
        # absolute path in each class warning. Keep the entire ordered list.
        return [dict(n, message=n["message"].replace(str(reference) + "/", str(builds) + "/"))
                for n in report["warnings"]]

    def compare_names():
        path = "debug/shared/names"
        expected = (reference / path).read_bytes().replace(os.fsencode(reference), os.fsencode(builds))
        assert expected and (builds / path).read_bytes() == expected, "lookup index differs"

    def build(*, clean, ok, initial=False):
        current = builds if not clean else reference
        if clean:
            if reference.exists():
                shutil.rmtree(reference)
            os.environ.update(TANDOOR_OUT=str(reference), TANDOOR_CACHE="off")
        try:
            args = ["build", ":app", "--locked"]
            if not initial:
                args.append("--offline")
            # The output path identifies a separate server. Only its JVM
            # survives. Remove the entire output tree, including state and
            # compiler caches, and forbid action-cache restores.
            report = tandoor(root, *args, ok=ok)
        finally:
            os.environ.pop("TANDOOR_OUT", None)
            os.environ["TANDOOR_CACHE"] = "on"
        if not ok:
            errors = [error for failed in report["failed"] if failed["step"] == ":shared kotlin"
                      for error in failed["errors"]]
            assert len(errors) == 1 and "androidOnly" in errors[0]["message"], report
            return None, (report["failed"], diagnostics(report))
        assert report["signed"]
        step, = [s for s in report["steps"] if s["step"] == ":shared kotlin"]
        if clean:
            assert step["why"].startswith("first time"), step
        classes = current / "debug/shared/kotlin"
        files = {p.relative_to(classes): sha(p) for p in classes.rglob("*") if p.is_file()}
        assert files and Path("sample/BannerKt.class") in files
        return step, (sha(Path(report["apk"])), files, diagnostics(report))

    previous_warnings = []

    def compare(label, *, whole=False, initial=False, ok=True, warnings=0):
        nonlocal previous_warnings
        step, result = build(clean=False, ok=ok, initial=initial)
        _, expected = build(clean=True, ok=ok)
        if not ok:
            assert result[0] == expected[0], (label, result[0], expected[0])
            # Failed builds may stop before dexing the independent leaf.
            # If only one did that work, the only extra warnings allowed
            # are the leaf rewrite and its two D8 hints.
            if result[1] != expected[1]:
                leaf = [n for n in previous_warnings if n["file"] is None and (
                    "/debug/leaf/kotlin:leaf/LeafKt.class: Unexpected error during rewriting of Kotlin metadata" in n["message"] or
                    n["message"].startswith("An error occurred when parsing kotlin metadata.") or
                    (n["message"].startswith("D8 ") and " supports Kotlin metadata through " in n["message"]))]
                assert any("leaf/LeafKt.class:" in n["message"] for n in leaf)
                fewer, more = sorted([result[1], expected[1]], key=len)
                assert [n for n in more if n in leaf] == leaf, (label, more, leaf)
                assert [n for n in more if n not in leaf] == fewer, (label, more, fewer)
                print(label, "leaf dex ran only on the", "warm" if more is result[1] else "clean", "side")
            print(label, "both rejected")
            return
        diff = [str(p) for p in result[1].keys() | expected[1].keys() if result[1].get(p) != expected[1].get(p)]
        print(label, step["why"], result[0], flush=True)
        assert not diff, (label, diff[:20])
        assert result[0] == expected[0], (label, "signed APK differs")
        if initial:
            assert result[:2] == cold[:2], "cold APK or shared classes differ"
        if result[2] != expected[2]:
            def lines(warnings):
                return [line for w in warnings for line in w["message"].splitlines()]
            difference = list(unified_diff(lines(expected[2]), lines(result[2]), lineterm=""))
            raise AssertionError((label, len(expected[2]), len(result[2]), difference[:40]))
        previous_warnings = expected[2]
        assert sum("use runLabel" in n["message"] for n in result[2]) == warnings, (label, result[2])
        if whole:
            assert "KMP fragment metadata changes" not in step["why"], (label, step)
        return step

    # Use equally primed external dex on both sides even if this fixture
    # runs alone. Validate the signed APK and classes from that cold build.
    _, cold = build(clean=True, initial=True, ok=True)
    compare("initial", whole=True, initial=True)
    # KT-89707 concerns duplicate source reporting. Change one common file
    # and require exactly one Kotlin step for it, with a clean result.
    banner.write_text(BANNER.replace("Panel(item)", 'val trimmed = prefix.trim()\n    render(trimmed)\n    Panel(item)'))
    unaffected = builds / "debug/shared/kotlin/sample/RunKt.class"
    before = unaffected.stat().st_mtime_ns
    changed = compare("KT-89707 statement, local and composable")
    assert changed["why"].count("Banner.kt") == 1, changed
    assert "KMP fragment metadata changes" in changed["why"] and "full compilation" not in changed["why"], changed
    assert unaffected.stat().st_mtime_ns == before, "compiler rebuilt the module"
    banner.write_text(BANNER)
    compare("undo")
    banner.write_text(BANNER + '\nfun extraLabel(value: String): String = value.trim()\n')
    compare("new function")
    inline.write_text(inline.read_text().replace("f(runLabel())", 'f(runLabel() + "!")'))
    changed = compare("inline function in a separate file")
    assert "KMP fragment metadata changes" in changed["why"], changed
    # First change only an unused implementation. A skipped consumer must
    # still have verified IC state when a later source change reaches it.
    leaf.write_text(leaf.read_text().replace('unrelated() = "initial"', 'unrelated() = "another"'))
    skipped = tandoor(root, "build", ":app", "--locked", "--offline")
    assert not any(s["step"] == ":shared kotlin" for s in skipped["steps"]), skipped
    _, expected = build(clean=True, ok=True)
    assert sha(Path(skipped["apk"])) == expected[0]
    assert diagnostics(skipped) == expected[2]
    banner.write_text(BANNER.replace("revision-000", "after-skip"))
    changed = compare("source edit after skipped dependency change")
    assert "KMP fragment metadata changes" in changed["why"], changed
    leaf.write_text(leaf.read_text().replace("value() = 1", 'value() = "fresh"'))
    changed = compare("changed dependency signature")
    assert "KMP fragment metadata changes" in changed["why"], changed
    leaf.write_text(leaf.read_text().replace('f("initial")', 'f("new inline body")'))
    changed = compare("changed inline dependency")
    assert "KMP fragment metadata changes" in changed["why"], changed
    base.write_text(base.read_text().replace("heading() + item.name", 'heading() + item.name.uppercase()'))
    compare("inline function beside expect", whole=True)
    platform.write_text(platform.read_text().replace('"hello"', '"changed"'))
    compare("actual", whole=True)
    base.write_text(base.read_text().replace("expect fun platform()", "expect fun platform(suffix: String = \"\")"))
    platform.write_text(platform.read_text().replace('actual fun platform() = "android"', 'actual fun platform(suffix: String) = "android" + suffix'))
    compare("paired signature", whole=True)
    typ.write_text(typ.read_text().replace("= 1", '= "one"'))
    retried = compare("KT-93225 inherited override and KT-89479 changed common ABI")
    assert "full compilation after fragment diagnostics" in retried["why"], retried
    nested.write_text(nested.read_text().replace("original", "updated"))
    retried = compare("KT-93122 nested constructor")
    assert "full compilation after fragment diagnostics" in retried["why"], retried
    overloaded.write_text(overloaded.read_text().replace("original", "updated"))
    retried = compare("KT-93466 overload constructor")
    assert "full compilation after fragment diagnostics" in retried["why"], retried
    resource.write_text(resource.read_text().replace("Title", "Revised title"))
    compare("regenerated Compose delegates", whole=True)
    helper = source("Extra", "class Extra")
    compare("added file", whole=True)
    moved = android / helper.name
    helper.rename(moved)
    compare("KT-93467 common to Android", whole=True)
    moved.rename(helper)
    compare("KT-93467 Android to common", whole=True)
    helper = helper.rename(common / "Renamed.kt")
    compare("renamed file", whole=True)
    helper.unlink()
    restored = compare("deleted file", whole=True)
    # Deletion may restore a complete cached result without the compiler's
    # IC files. Establish a fresh graph before testing the warning retry.
    banner.write_text(BANNER.replace("revision-000", "after-deletion"))
    compare("seed after deletion", whole="restored from the action cache" in restored["why"])
    # A new warning must discard the trial, rebuild, show the diagnostic
    # exactly once and leave no evidence to trust a subsequent partial edit.
    banner.write_text(BANNER.replace("label()", "oldLabel()"))
    warned = compare("new diagnostic", warnings=1)
    assert "full compilation after fragment diagnostics" in warned["why"], warned
    consumer.write_text(consumer.read_text() + '\nfun another() = runLabel()\n')
    compare("pre-existing warning in unchanged file", whole=True, warnings=1)
    consumer.write_text(consumer.read_text().replace("another() = runLabel()", "another() = oldLabel()"))
    compare("second deprecation", whole=True, warnings=2)
    banner.write_text(BANNER.replace("revision-000", "warning-gone"))
    compare("only first diagnostic removed", whole=True, warnings=1)
    consumer.write_text(consumer.read_text().replace("another() = oldLabel()", "another() = runLabel().trim()"))
    compare("last diagnostic removed", whole=True)
    banner.write_text(BANNER.replace("label()", "androidOnly()"))
    compare("KT-62686 illegal platform read", ok=False)
    banner.write_text(BANNER.replace("revision-000", "after-error"))
    compare("after error")

    # A full compile, a different graph, then an exact restore. The latter
    # has no IC files of its own and must not inherit the second graph.
    ic = builds / "debug/shared/ic"
    a = platform.read_text() + '\nfun fromCache() = runLabel()\n'
    platform.write_text(a)
    compare("cache A", whole=True)
    assert (ic / "last-build.bin").is_file()
    platform.write_text(a.replace("fromCache() = runLabel()", 'fromCache() = "B"'))
    compare("cache B", whole=True)
    assert (ic / "last-build.bin").is_file()
    platform.write_text(a)
    restored = compare("cached A", whole=True)
    assert restored["why"] == "restored from the action cache" and not ic.exists(), restored
    compare_names()
    structural = BANNER.replace("Panel(item)", "val text = prefix.trim()\n    render(text)\n    Panel(item)")
    banner.write_text(structural)
    step = compare("statement after cached A", whole=True)
    assert "full compilation for Kotlin Multiplatform" in step["why"], step
    compare_names()
    for marker in ("first", "second"):
        banner.write_text(structural.replace("revision-000", marker))
        step = compare("literal " + marker)
        assert "KMP fragment metadata changes" in step["why"], step
    banner.write_text(banner.read_text().replace("render(text)", "render(text.uppercase())"))
    step = compare("statement after two literals")
    assert "KMP fragment metadata changes" in step["why"], step

    # A function reference starts with a colon but is a real supertype
    # delegate. Prove the guard remains in force on an existing file set.
    wrapper = source("Wrapper", "class Wrapper : Function0<String> by /* delegate */ ::runLabel")
    compare("callable delegate added", whole=True)
    banner.write_text(BANNER.replace("Panel(item)", 'render(prefix.trim())\n    Panel(item)'))
    step = compare("structural edit beside callable delegate", whole=True)
    assert "full compilation for Kotlin Multiplatform" in step["why"], step
    assert not ic.exists()
    banner.write_text(banner.read_text().replace("revision-000", "isolated"))
    compare("Compose text beside callable delegate")
    assert not ic.exists()
    # Compose can encode source offsets in more than the string constant.
    # Use an ordinary method for the required isolated-compiler control.
    run_label.write_text(run_label.read_text().replace(seed, seed + "-a"))
    compare("whole reference for the isolated edit", whole=True)
    assert (ic.parent / ".kmp-edit/input").read_text() == run_label.read_text()
    run_label.write_text(run_label.read_text().replace(seed + "-a", seed + "-b"))
    step = compare("isolated literal with delegate")
    assert "KMP string edit" in step["why"] and not ic.exists(), step
    # Leaving the isolated compiler must start a new graph even if the
    # same module was previously eligible for fragment compilation.
    wrapper.unlink()
    banner.write_text(banner.read_text().replace("prefix.trim()", "prefix.lowercase()"))
    compare("statement leaving isolated edits", whole=True)
    assert (ic / "last-build.bin").is_file()
    banner.write_text(banner.read_text().replace("prefix.lowercase()", "prefix.uppercase()"))
    step = compare("statement on the fresh graph")
    assert "KMP fragment metadata changes" in step["why"], step


if __name__ == "__main__":
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    with TemporaryDirectory(prefix="kmp-fragments-") as folder:
        project = Path(folder).resolve()
        try:
            check(project)
        finally:
            subprocess.run([TANDOOR, "stop"], cwd=project, check=True)
            subprocess.run([TANDOOR, "stop"], cwd=project, check=True,
                           env=dict(os.environ, TANDOOR_OUT=str(project / ".control"), TANDOOR_CACHE="off"))
