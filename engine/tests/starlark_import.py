"""Exercise both real query CLIs with small local rules, then build the imported projects.

Run with an absolute path to the engine. Requires Bazel 9.4, Buck2, JDK 17+
and the Android SDK (platform 36). The rule stubs describe graphs only.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile


def write(root, name, text):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def fixture(root, tool):
    bazel = tool == "bazel"
    if bazel:
        write(root, "MODULE.bazel", 'module(name = "fixture")\n')
        write(root, ".bazelversion", "9.4.0\n")
        # The importer needs the effective compiler flags even if ordinary aquery output hides them.
        write(root, ".bazelrc", "aquery --noinclude_commandline\n")
        preamble = """
def _impl(ctx):
    if ctx.label.name == "base":
        jar = ctx.actions.declare_file("base.jar")
        ctx.actions.run_shell(outputs=[jar], command="exit 1", mnemonic="Javac",
                              arguments=["--javacopts", "--release", "11", "--"])
        return [DefaultInfo(files=depset([jar]))]
    if ctx.attr.is_suite:
        output = ctx.actions.declare_file(ctx.label.name)
        ctx.actions.write(output, "exit 1", is_executable=True)
        return [DefaultInfo(executable=output)]
    return [DefaultInfo()]

def _rule(test=False):
    return rule(implementation=_impl, test=test, attrs={
        "is_suite": attr.bool(default=test),
        "srcs": attr.label_list(allow_files=True),
        "manifest": attr.label(allow_single_file=True),
        "deps": attr.label_list(),
        "plugins": attr.string_list(),
    })
"""
    else:
        write(root, ".buckconfig", "[cells]\nroot = .\nprelude = prelude\n[buck2]\nfile_watcher = fs_hash_crawler\n")
        write(root, "prelude/.buckconfig", "")
        write(root, "prelude/prelude.bzl", "")
        preamble = """
def _impl(ctx):
    return [DefaultInfo()]

def _rule():
    return rule(impl=_impl, attrs={
        "srcs": attrs.list(attrs.source(), default=[]),
        "manifest": attrs.option(attrs.source(), default=None),
        "deps": attrs.list(attrs.dep(), default=[]),
        "plugins": attrs.list(attrs.string(), default=[]),
    })
"""
    kinds = ["kt_jvm_library" if bazel else "kotlin_library",
             "kt_jvm_test" if bazel else "kotlin_test", "android_binary", "external_jar"]
    rules = [f"{kind} = _rule()" for kind in kinds]
    if bazel:
        rules[1] = "kt_jvm_test = _rule(test=True)"
    write(root, "demo/rules.bzl", preamble + "\n".join(rules) + "\n")
    write(root, "demo/BUILD.bazel" if bazel else "demo/BUCK", f"""
load(":rules.bzl", {", ".join(map(repr, kinds))})
{kinds[0]}(name="base", srcs=["Base.kt"])
{kinds[0]}(name="demo", srcs=["Greeting.kt"], deps=[":base"])
{kinds[0]}(name="bad", srcs=["Greeting.kt"], plugins=["custom"])
external_jar(name="junit")
{kinds[1]}(name="GreetingTest", srcs=["GreetingTest.kt"], deps=[":demo", ":junit"])
android_binary(name="app", manifest="AndroidManifest.xml", deps=[":demo"])
""")
    write(root, "demo/Unused.kt", "deliberate syntax error")
    write(root, "demo/Base.kt", "package demo\nfun base() = 41\n")
    write(root, "demo/Greeting.kt", "package demo\nfun answer() = base() + 1\n")
    write(root, "demo/GreetingTest.kt", """package demo
class GreetingTest {
    @org.junit.Test fun value() = org.junit.Assert.assertEquals(42, answer())
}
""")
    write(root, "demo/AndroidManifest.xml", """<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="demo.app">
    <uses-sdk android:minSdkVersion="24" android:targetSdkVersion="36"/>
    <application/>
</manifest>""")


def exercise(directory, tool, engine):
    root = directory / "source"
    fixture(root, tool)
    output = directory / "new project"

    def run(cwd, *args, ok=True):
        result = subprocess.run([engine, *args, "--json"], cwd=cwd, text=True, stdout=subprocess.PIPE,
                                env=dict(os.environ, CI="true"), timeout=300)
        data = json.loads(result.stdout)
        assert (result.returncode == 0) == data["ok"] == ok, (args, data)
        return data

    command = ("import", "--" + tool)
    target = (*command, "//demo:demo", "--test-target", "//demo:GreetingTest")
    mapped = (*target, "--maven", "//demo:junit=junit:junit:4.13.2")
    try:
        blocked = run(root, *command, "//demo:bad", "--output", output, ok=False)
        assert "plugins" in str(blocked), blocked
        missing = run(root, *target, "--output", output, ok=False)
        assert "external_jar" in str(missing), missing
        assert not output.exists()
        preview = run(root, *mapped, "--dry-run")
        assert preview["dryRun"] and preview["files"] == 3 and not preview["verified"]
        if tool == "bazel":
            assert "java 11" in preview["xdl"]["demo/base/tandoor.xdl"], preview
            assert 'includeClasses ["demo/GreetingTest.class"]' in preview["xdl"]["demo/tandoor.xdl"], preview
        report = run(root, *mapped, "--output", output)
        assert report["xdl"] == preview["xdl"] and report["module"] == ":demo"
        assert report["sources"] == preview["sources"]
        for dest, source in report["sources"].items():
            assert (output / dest).read_bytes() == (root / source).read_bytes()
        assert report["modules"] == {"//demo:demo": ":demo", "//demo:base": ":demo:base"}
        assert not list(output.rglob("Unused.kt")) and not (root / "tandoor.xdl").exists()
        assert not list(directory.glob(".tandoor-import-*"))
        run(root, *mapped, "--output", output, ok=False)
        run(output, "check")
        jar = run(output, "build", ":demo", "--locked")["jar"]
        with ZipFile(jar) as archive:
            assert "demo/GreetingKt.class" in archive.namelist()
        assert run(output, "test", ":demo", "--again", "--locked")["passed"] == 1
        app = directory / "android"
        android = run(root, *command, "//demo:app", "--compile-sdk", "36", "--output", app)
        assert "Signing keys" in str(android["advice"])
        apk = run(app, "build", ":demo:app", "--locked")["apk"]
        with ZipFile(apk) as archive:
            assert "AndroidManifest.xml" in archive.namelist() and "classes.dex" in archive.namelist()
    finally:
        subprocess.run([tool, "shutdown" if tool == "bazel" else "kill"], cwd=root, timeout=90)
    print(f"{tool}: imported and built a JVM library, a host test and an Android app", flush=True)


if __name__ == "__main__":
    for name in ("bazel", "buck2"):
        with TemporaryDirectory() as folder:
            exercise(Path(folder).resolve(), name, Path(sys.argv[1]).resolve())
