"""Check Kotlin compile jars, fallback edges and clean parity on every edit and undo."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time
from zipfile import ZipFile

from ksp_edits import data, write

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def project(root):
    write(root / "tandoor.xdl", """project {
  name "pipeline"
  defaultVariant "debug"
  repositories [:google, "https://maven-central.storage-download.googleapis.com/maven2/", :mavenCentral]
  tools { kotlin "2.4.21", ksp "2.3.12", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    write(root / "api/tandoor.xdl", "jvmLibrary {}")
    write(root / "api/src/main/kotlin/Other.kt", "package demo\nclass Other\n")
    write(root / "lib/tandoor.xdl", """androidLibrary {
  namespace "demo.lib"
  dependencies { implementation [:projects.api] }
}
""")
    write(root / "lib/src/main/kotlin/Lib.kt", """package demo
fun answer() = number() + twice(4)
fun other() = Other()
""")
    write(root / "mixed/tandoor.xdl", "jvmLibrary {}")
    write(root / "mixed/src/main/kotlin/Mixed.kt", "package demo\nfun mixed() = Java.value()\n")
    write(root / "mixed/src/main/java/Java.java",
          "package demo; public class Java { public static int value() { return 6; } }")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "demo.app"
  applicationId "demo.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildTypes [debug: { unsigned true }]
  dependencies { implementation [:projects.lib, :projects.mixed] }
}
""")
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root / "app/src/main/kotlin/App.kt", "package demo\nfun result() = answer() + mixed()\n")


def edit(root, body=1, result="Int", inline=2):
    write(root / "api/src/main/kotlin/Api.kt", f"""package demo
private fun secret(): Int = {body}
fun number(): {result} = secret().to{result}()
""")
    write(root / "api/src/main/kotlin/Inline.kt", f"""package demo
@Suppress("NOTHING_TO_INLINE")
inline fun twice(n: Int): Int = n * {inline}
""")


def tandoor(root, *args):
    result = subprocess.run(["tandoor", *args, "--json"], cwd=root, text=True, stdout=subprocess.PIPE)
    assert result.returncode == 0, result.stdout[:4000]
    return json.loads(result.stdout)


def lock(root):
    """Give a throttled repository time to recover before timing any builds."""
    for delay in (60, 120, None):
        result = subprocess.run(["tandoor", "lock", "--json"], cwd=root, text=True, stdout=subprocess.PIPE)
        if result.returncode == 0:
            return
        print(result.stdout, flush=True)
        if result.returncode != 1 or delay is None:
            result.check_returncode()
        # The resolver can group several failures in one diagnostic, each
        # followed by the list of modules that requested the dependency.
        errors = json.loads(result.stdout)["errors"]
        failures = [line for error in errors for line in error["message"].splitlines()
                    if not line.startswith("  used by ")]
        if not failures or not all(line.endswith(": the server says 429 Too Many Requests") for line in failures):
            result.check_returncode()
        print(f"Dependency download rate limited. Retrying tandoor lock in {delay}s.", flush=True)
        time.sleep(delay)


def build(root, label, offline=True):
    start = time.monotonic()
    args = ["build", "--locked"] + (["--offline"] if offline else [])
    report = tandoor(root, *args)
    elapsed = time.monotonic() - start
    steps = {s["step"] for s in report["steps"]}
    print(f"{label:20} {elapsed:.3f}s  {sorted(s for s in steps if s.endswith(' kotlin'))}", flush=True)
    out = root / ".tandoor/debug"
    files = [f for part in ("kotlin", "javac", "ksp") for f in out.glob(f"*/{part}/**/*") if f.is_file()]
    files.extend(out.glob("*/abi.jar"))
    files.append(Path(report["apk"]))
    hashes = {str(f.relative_to(out)): hashlib.sha256(f.read_bytes()).digest() for f in files}
    return elapsed, steps, hashes


def run(root, benchmark):
    project(root)
    edit(root)
    lock(root)
    _, _, initial = build(root, "initial", offline=False)
    assert not build(root, "unchanged")[1]
    if benchmark:
        samples = []
        pid = (root / ".tandoor/debug/worker.pid").read_text().strip()
        rss = []
        for i in range(8):
            edit(root, body=i + 2)
            samples.append(build(root, "private body")[0])
            rss.append(int(subprocess.check_output(["ps", "-o", "rss=", "-p", pid])))
        print(f"Worker RSS after each edit, maximum {max(rss) / 1024:.1f} MiB")
        print(f"Warm private body median (7 edits after warmup) {statistics.median(samples[1:]):.3f}s")
        return

    out = root / ".tandoor/debug"
    jar = out / "api/abi.jar"
    with ZipFile(jar) as archive:
        assert "demo/Other.class" in archive.namelist()
        assert "META-INF/api.kotlin_module" in archive.namelist(), archive.namelist()
        assert archive.read("demo/ApiKt.class") != (out / "api/kotlin/demo/ApiKt.class").read_bytes()
        assert archive.read("demo/InlineKt.class") == (out / "api/kotlin/demo/InlineKt.class").read_bytes()

    def seen(step):
        return {key for key, _ in json.loads((out / "state.json").read_text())["steps"][step]["saw"]}

    versions = json.loads((out / "state.json").read_text())["outs"]
    for mod in (":api", ":lib"):
        assert versions[f"{mod} abi.jar"]["snap"] == versions[f"{mod} kotlin"]["snap"]
        assert versions[f"{mod} abi.jar"]["all"] != versions[f"{mod} kotlin"]["all"]
    assert ":api abi.jar" in seen(":lib kotlin")
    assert {":lib abi.jar", ":mixed javac", ":mixed kotlin"} <= seen(":app kotlin")
    assert not (out / "mixed/abi.jar").exists()
    api = "api/abi.jar"
    lib = "lib/kotlin/demo/LibKt.class"
    apk = next(k for k in initial if k.endswith(".apk"))

    def parity(label, outputs):
        shutil.rmtree(out)
        _, _, clean = build(root, "clean " + label)
        assert clean == outputs, (label, [k for k in clean.keys() | outputs.keys() if clean.get(k) != outputs.get(k)])

    for label, change in (("private", dict(body=8)), ("public", dict(result="Long")), ("inline", dict(inline=5))):
        for undo in (False, True):
            name = label + (" undo" if undo else "")
            edit(root, **({} if undo else change))
            _, steps, outputs = build(root, name)
            assert ":api kotlin" in steps
            assert (":lib kotlin" in steps) == (label != "private"), steps
            assert (outputs[api] == initial[api]) == (undo or label == "private")
            assert (outputs[lib] == initial[lib]) == (undo or label == "private")
            assert (outputs[apk] == initial[apk]) == undo
            if label == "private":
                why = tandoor(root, "why", ":lib")["steps"]
                assert any(not s["ran"] and "ABI jar unchanged" in s["why"] for s in why), why
            if undo:
                assert outputs == initial
            parity(name, outputs)

    for damaged in (False, True):
        if damaged:
            jar.write_bytes(b"broken")
        else:
            jar.unlink()
        assert build(root, "repair ABI")[2] == initial

    # A new Java file on an existing edge must retire the jar. Removing
    # the last Java file must not leak stale javac output to Kotlin.
    extra = root / "api/src/main/java/Extra.java"
    write(extra, "package demo; public class Extra {}")
    _, _, mixed = build(root, "add Java")
    assert not jar.exists() and {":api javac", ":api kotlin"} <= seen(":lib kotlin")
    parity("add Java", mixed)
    extra.unlink()
    _, _, restored = build(root, "remove Java")
    assert restored == initial and ":api abi.jar" in seen(":lib kotlin")
    parity("remove Java", restored)

    # An extra compiler argument forces full classes on both sides of lib.
    # Suppressing warnings should leave all runtime bytes identical.
    config = root / "lib/tandoor.xdl"
    original = config.read_text()
    write(config, original.replace("androidLibrary {", 'androidLibrary {\n  kotlin { compilerArguments ["-nowarn"] }'))
    lock(root)
    _, _, full = build(root, "full classpath")
    assert ":api kotlin" in seen(":lib kotlin") and ":lib kotlin" in seen(":app kotlin")
    assert full == {k: v for k, v in initial.items() if k != "lib/abi.jar"}
    parity("full classpath", full)
    write(config, original)
    lock(root)
    assert build(root, "restore ABI")[2] == initial
    parity("restore ABI", initial)

    # The Compose compiler and Room's KSP processor must see the real classes.
    app = root / "app/tandoor.xdl"
    write(app, app.read_text().replace("  dependencies { implementation [:projects.lib, :projects.mixed] }", """
  compose { addLibraries false }
  dependencies {
    implementation [:projects.lib, :projects.mixed, "androidx.compose.runtime:runtime:1.11.4",
      "androidx.room:room-runtime:2.8.5"]
    ksp ["androidx.room:room-compiler:2.8.5"]
  }"""))
    write(root / "app/src/main/kotlin/Data.kt", data(0))
    write(root / "app/src/main/kotlin/Screen.kt", """package demo
import androidx.compose.runtime.Composable
@Composable fun Screen() { println(result()) }
""")
    lock(root)
    _, steps, compose = build(root, "Compose + KSP", offline=False)
    assert ":app ksp" in steps and any("Store_Impl" in k for k in compose)
    for step in (":app kotlin", ":app ksp"):
        assert ":lib kotlin" in seen(step) and ":lib abi.jar" not in seen(step)
    for result in ("Long", "Int"):
        edit(root, result=result)
        _, steps, outputs = build(root, result)
        assert ":app kotlin" in steps and (outputs == compose) == (result == "Int")
        parity(result, outputs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--benchmark", action="store_true", help="time the same edits on older binaries")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        os.environ["TANDOOR_OUT"] = str(root / ".tandoor")
        os.environ.pop("CI", None)
        try:
            run(root, parser.parse_args().benchmark)
        finally:
            subprocess.run(["tandoor", "stop"], cwd=root, check=True)
