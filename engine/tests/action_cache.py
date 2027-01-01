"""The action cache: reuse between workspaces, damage, eviction, a loopback HTTP server, and clean parity after edits."""
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from zipfile import ZipFile

from aidl_apt import tandoor_bin, tandoor_env, sha256
from kapt import write
from steps import tool

RESTORED = "restored from the action cache"
FLAGS = ("--locked", "--offline")
TOKEN = "hunter2-token"
# What the fixture has of each kind of action.
EXPECTED = {
    ":core kotlin", ":core javac", ":core dex", ":ui resources", ":ui manifest", ":ui kotlin", ":ui javac", ":ui dex",
    ":app resources", ":app manifest", ":app link", ":app R dex", ":app kotlin", ":app dex", ":app step config",
}
# Where to look when only other modules changed: for each Kotlin compile that saw some, and each snapshot they had.
HINTS = {"latest": 2, "snapshot": 6}


def project(root):
    wasm = tool(root)
    write(root, "tandoor.xdl", """project {
  name "cached"
  tools { kotlin "2.3.0", androidBuildTools "36.0.0" }
  defaultVariant "debug"
}""")
    write(root, "core/tandoor.xdl", "jvmLibrary { java 17 }")
    write(root, "core/src/main/kotlin/Core.kt", """package sample.core
class Core { fun number() = 7; inline fun twice(f: () -> Int) = f() + f() }
@Deprecated("old") fun old() = 1
fun uses() = old()
""")
    write(root, "core/src/main/java/sample/core/Plain.java",
          "package sample.core; public class Plain { public static Runnable r() { return () -> System.out.println(new Core().number()); } }")
    write(root, "ui/tandoor.xdl", """androidLibrary {
  namespace "sample.ui", compileSdk 36, minSdk 24, java 17
  dependencies { api [:projects.core] }
}""")
    write(root, "ui/src/main/res/values/strings.xml", '<resources><string name="title">Title</string></resources>')
    write(root, "ui/src/main/res/layout/row.xml", """<TextView xmlns:android="http://schemas.android.com/apk/res/android"
  android:id="@+id/row" android:text="@string/title" android:layout_width="1dp" android:layout_height="1dp"/>""")
    write(root, "ui/src/main/kotlin/Ui.kt", """package sample.ui
import sample.core.Core
object Ui { fun title() = R.string.title + Core().twice { Core().number() } }
""")
    write(root, "ui/src/main/java/sample/ui/Row.java", "package sample.ui; public class Row { int id = R.id.row; }")
    write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app", applicationId "sample.app", compileSdk 36, minSdk 24, targetSdk 36, java 17
  versionCode 1, versionName "1"
  dependencies { implementation [:projects.ui] }
  steps [config: { tool "tool.wasm", sha256 "%s", attach "generatedAssets", cache true, args ["c"], inputs ["input"], outputs ["config"] }]
}""" % sha256(wasm))
    write(root, "app/input/config", "one")
    write(root, "app/src/main/AndroidManifest.xml", '<manifest><application android:label="@string/title" '
          'xmlns:android="http://schemas.android.com/apk/res/android"/></manifest>')
    write(root, "app/src/main/res/values/strings.xml", '<resources><string name="app">App</string></resources>')
    write(root, "app/src/main/kotlin/App.kt", "package sample.app\nfun title() = sample.ui.Ui.title() + R.string.app\n")
    for left in ("tool.c", "step.o"):
        (root / left).unlink()


class Machine:
    """A store and an environment. Only the downloaded files are shared, and nothing changes those."""

    def __init__(self, folder, base, **env):
        self.folder, self.store = folder, folder / "store"
        folder.mkdir()
        self.store.mkdir()
        for part in base.iterdir() if base else []:
            if part.name == "files":
                (self.store / "files").symlink_to(part.resolve(), target_is_directory=True)
            elif part.name != "actions":
                shutil.copytree(part, self.store / part.name, symlinks=True)
        self.env = {"TANDOOR_STORE": str(self.store), **env}

    def run(self, root, *args, ok=True, **env):
        full = tandoor_env({**self.env, **env})
        done = subprocess.run([tandoor_bin(), *args, "--json"], cwd=root, text=True, capture_output=True, env=full)
        assert "hunter2" not in done.stdout + done.stderr, "a credential was printed"
        report = json.loads(done.stdout)
        assert (done.returncode == 0) == report["ok"] == ok, (args, report, done.stderr)
        return report

    def build(self, root, *flags, **env):
        report = self.run(root, "build", "--once", *(flags or FLAGS), **env)
        return report, sha256(report["apk"])

    def library(self, root, *flags, **env):
        """Only :core, which needs no Android: quick, for the many ways in which a server can fail."""
        report = self.run(root, "build", ":core", "--once", *flags, **env)
        return report, sha256(report["jar"])

    def copy(self, source, name):
        root = self.folder / name
        root.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(source, root, ignore=shutil.ignore_patterns(".tandoor"))
        return root

    def entries(self):
        return sorted(p for p in (self.store / "actions/ac").glob("*/*"))

    def blobs(self):
        return sorted(p for p in (self.store / "actions/cas").glob("*/*"))


def restored(report):
    return {s["step"] for s in report["steps"] if s["why"] in (RESTORED, "restored verified generator outputs")}


def warnings(report):
    return "\n".join(w["message"] for w in report["warnings"])


def outputs(root):
    return tree(root / ".tandoor/debug")


def tree(at):
    """Everything a build leaves except logs, records, and Kotlin's own caches, which name folders of the machine."""
    skip = {"ic", "names", "snapshots", "classes", "state.json", "worker.log", "worker.pid", "apk-state"}
    found = {}
    for p in sorted(at.rglob("*")):
        rel = p.relative_to(at)
        inside = rel.parts[:1] if rel.parts[0] in skip else rel.parts[1:2]
        if p.is_file() and not skip & set(inside):
            found[str(rel)] = sha256(p)
    return found


def differ(a, b):
    a, b = outputs(a), outputs(b)
    return sorted(n for n in a.keys() | b.keys() if a.get(n) != b.get(n))


def check_snapshots(work, base, source):
    """A complete Kotlin + javac hit needs no compiler process in a fresh workspace."""
    m = Machine(work / "snapshots", base)

    def snapshots(root):
        state, = (root / ".tandoor").glob("*/state.json")
        versions = json.loads(state.read_text())["outs"]
        result = {}
        for step in (":core kotlin", ":core javac"):
            path = Path(versions[step]["snap"])
            assert path.parent == state.parent / "snapshots"
            checksum = sha256(path)
            assert path.name == checksum[:32] + ".snap"
            result[step] = checksum
        return result

    first = m.copy(source, "first")
    cold, jar = m.library(first, *FLAGS)
    assert not restored(cold) and list((first / ".tandoor").rglob("worker.pid"))
    second = m.copy(source, "second workspace")
    warm, same = m.library(second, *FLAGS)
    assert same == jar and restored(warm) == {":core kotlin", ":core javac"}, warm["steps"]
    assert not list((second / ".tandoor").rglob("worker.pid"))
    assert snapshots(first) == snapshots(second)
    # A changed public API must replace the restored snapshot.
    src = second / "core/src/main/kotlin/Core.kt"
    src.write_text(src.read_text().replace("number() = 7", "number() = 7L"))
    _, changed = m.library(second, *FLAGS)
    assert snapshots(second)[":core kotlin"] != snapshots(first)[":core kotlin"]
    clean = m.copy(second, "reference")
    _, reference = m.library(clean, *FLAGS, TANDOOR_CACHE="off")
    assert changed == reference and snapshots(second) == snapshots(clean)


def check_workspaces(work, base, source):
    m = Machine(work / "local", base)
    first = m.copy(source, "first")
    cold, apk = m.build(first)
    assert not restored(cold) and EXPECTED <= {s["step"] for s in cold["steps"]}, cold["steps"]
    # The path of a workspace neither decides about reuse nor travels with the results.
    for f in m.entries() + m.blobs():
        assert str(m.folder).encode() not in f.read_bytes(), f
    second = m.copy(source, "a much longer/second workspace")
    warm, same = m.build(second)
    assert restored(warm) == EXPECTED and same == apk, warm["steps"]
    # A restored compile says what the real one said.
    assert "old" in warnings(cold) and "old" in warnings(warm).replace(str(second), str(first)), (warnings(cold), warnings(warm))
    assert str(first) not in json.dumps(warm)
    clean = m.copy(source, "clean")
    report, plain = m.build(clean, TANDOOR_CACHE="off")
    assert not restored(report) and plain == apk
    assert not differ(second, clean) and not differ(first, clean), (differ(second, clean), differ(first, clean))
    assert not m.build(second)[0]["steps"]
    # Another variant of a compiler option is another action.
    config = second / "core/tandoor.xdl"
    config.write_text("jvmLibrary { java 17, kotlin { compilerArguments [\"-Xno-param-assertions\"] } }")
    changed, _ = m.build(second)
    assert ":core kotlin" not in restored(changed) and any(s["step"] == ":core kotlin" for s in changed["steps"])
    # An argument that may name a file switches the cache off for that step.
    config.write_text("jvmLibrary { java 17, kotlin { compilerArguments [\"-Xdump-perf=perf.txt\"] } }")
    count = m.run(second, "cache", "status")["kinds"]["kotlin"]["entries"]
    m.build(second)
    assert m.run(second, "cache", "status")["kinds"]["kotlin"]["entries"] == count
    # A failing compile leaves nothing behind.
    config.write_text("jvmLibrary { java 17 }")
    bad = write(second, "core/src/main/kotlin/Core.kt", "package sample.core\nclass Core {")
    before = m.entries()
    m.run(second, "build", "--once", *FLAGS, ok=False)
    assert m.entries() == before, bad
    # aapt2's messages name the real file, also when the compiled file comes from the cache.
    shutil.copy(source / "core/src/main/kotlin/Core.kt", bad)
    layout = second / "ui/src/main/res/layout/row.xml"
    layout.write_text(layout.read_text().replace("@string/title", "@string/missing"))
    for root in (second, m.copy(second, "third")):
        errors = json.dumps(m.run(root, "build", "--once", *FLAGS, ok=False)["failed"])
        assert f"{root}/ui/src/main/res/layout/row.xml" in errors and "tandoor-root" not in errors, errors


def check_edits(work, base, source):
    """Edits on top of restored outputs, in the process that stays, give what a clean build without a cache gives."""
    m = Machine(work / "edits", base, CI="")
    seed = m.copy(source, "seed")
    _, original = m.build(seed)
    root, clean = m.copy(source, "root"), m.copy(source, "clean")

    def build():
        report = m.run(root, "build", *FLAGS)
        return report, sha256(report["apk"])

    def compare(name, text, *, skips=()):
        was = (root / name).read_text()
        for r in (root, clean):
            write(r, name, text(was))
        report, apk = build()
        shutil.rmtree(clean / ".tandoor", ignore_errors=True)
        plain, expected = m.build(clean, TANDOOR_CACHE="off")
        assert apk == expected and not restored(plain), name
        assert not differ(root, clean), (name, differ(root, clean))
        ran = {s["step"] for s in report["steps"]}
        assert not ran & set(skips), report["steps"]
        for r in (root, clean):
            write(r, name, was)
        _, undone = build()
        assert undone == original, f"{name}: undo"

    try:
        report, apk = build()
        assert restored(report) == EXPECTED and apk == original
        # The names that the restored modules looked up came along: a new one does not reach them.
        compare("core/src/main/kotlin/Core.kt", lambda t: t + "fun added() = 3\n", skips=[":ui kotlin", ":app kotlin"])
        compare("core/src/main/kotlin/Core.kt", lambda t: t.replace("= 7", "= 8").replace("f() + f()", "f() * f()"))
        compare("ui/src/main/res/values/strings.xml", lambda t: t.replace("Title", "Other"))
        compare("app/input/config", lambda t: "two")
    finally:
        subprocess.run([tandoor_bin(), "stop"], cwd=root, env=tandoor_env(m.env), check=True)


def check_callers(work, base, source):
    """A new folder with an edit in :core: Kotlin above it comes from the cache only if no name it looked up changed."""
    m = Machine(work / "callers", base)
    source = m.copy(source, "main")
    core = "core/src/main/kotlin/Core.kt"
    ui = "ui/src/main/kotlin/Ui.kt"
    write(source, core, (source / core).read_text() + "const val VALUE = 11\n")
    write(source, ui, (source / ui).read_text().replace("R.string.title", "R.string.title + sample.core.VALUE"))
    # Kotlin can report nothing for this source. The caller still needs the
    # exact lookup rows of Ui.kt, especially for the constant and inline edits.
    write(source, "ui/src/main/kotlin/Labels.kt", """package sample.ui
object Labels {
    // A literal-only file next to a file that reads :core.
    const val FIRST = "a"
    const val SECOND = "b"
}
""")
    m.build(source)
    above = {":ui kotlin", ":app kotlin"}
    edits = {
        "private": (lambda t: t + "private fun hidden(x: Int) = x * 31\n", above),
        "public": (lambda t: t + "fun added() = 3\n", above),
        "body": (lambda t: t.replace("= 7", "= 8"), above),
        "constant": (lambda t: t.replace("VALUE = 11", "VALUE = 12"), {":app kotlin"}),
        "inline": (lambda t: t.replace("f() + f()", "f() * f()"), {":app kotlin"}),
        "type": (lambda t: t.replace("fun number() = 7", "@JvmOverloads fun number(x: Int = 1) = 7 + x"), {":app kotlin"}),
        # The class that :ui uses gets a supertype, which may bring members.
        "supertype": (lambda t: t.replace("class Core {", "interface Base { fun more() = 1 }\nclass Core : Base {"), {":app kotlin"}),
    }

    def check(name, prepare=lambda store: None, reused=None):
        edit, expected = edits[name]
        expected = expected if reused is None else reused
        # Every edit starts from what main saved and nothing else, as a pull request does.
        job = Machine(work / f"callers-{name}-{prepare.__name__.strip('<>')}", base)
        shutil.copytree(m.store / "actions", job.store / "actions")
        prepare(job.store)
        root, clean = job.copy(source, "root"), job.copy(source, "clean")
        for r in (root, clean):
            write(r, core, edit((r / core).read_text()))
        report, apk = job.build(root)
        reference, plain = job.build(clean, TANDOOR_CACHE="off")
        diagnostics = [w["message"].replace(str(root), str(clean)) for w in report["warnings"]
                       if not w["message"].startswith("removed a damaged action cache entry")]
        assert sorted(diagnostics) == sorted(w["message"] for w in reference["warnings"]), name
        got = restored(report) & above
        assert apk == plain and not differ(root, clean), (name, differ(root, clean))
        assert got <= expected if name in ("constant", "inline", "type", "supertype") else got == expected, (name, got, report["steps"])
        assert ":ui kotlin" in got or ":ui kotlin" not in expected, (name, got)
        # The record of the restored compile is a good start for the next build.
        assert not {s["step"] for s in job.build(root)[0]["steps"]}

    def damaged(store):
        for f in (store / "actions/ac").glob("*/*"):
            if b"\nsnapshot " in f.read_bytes()[:200]:
                f.write_bytes(b"x")

    def missing(store):
        for f in (store / "actions/ac").glob("*/*"):
            if b"\nlatest " in f.read_bytes()[:200]:
                f.unlink()

    for name in edits:
        check(name)
    check("private", missing, reused=set())
    check("private", damaged, reused=set())


def check_compose_callers(work, base, _):
    """Compose code depends on whether a class of another module is stable, which a private member decides."""
    source = work / "compose-source"
    write(source, "tandoor.xdl", """project {
  name "composed"
  tools { kotlin "2.5.0", androidBuildTools "36.0.0" }
  defaults [Module { java 17 }, Android { compileSdk 36, minSdk 24 }]
}""")
    compose = 'compose { addLibraries false }\n  dependencies { %s }'
    runtime = '"androidx.compose.runtime:runtime:1.11.4"'
    write(source, "model/tandoor.xdl", 'androidLibrary {\n  namespace "sample.model"\n  %s\n}' % compose % f"api [{runtime}]")
    write(source, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app", applicationId "sample.app", targetSdk 36, versionCode 1, versionName "1"
  %s
}""" % compose % "implementation [:projects.model]")
    write(source, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    model = "model/src/main/kotlin/Model.kt"
    write(source, model, """package sample.model
import androidx.compose.runtime.Composable
class Model(val name: String) {
    fun size() = name.length
}
class Holder<T>(val value: T)
@Composable fun Label(model: Model) { println(model.name) }
""")
    write(source, "app/src/main/kotlin/App.kt", """package sample.app
import androidx.compose.runtime.Composable
import sample.model.*
@Composable fun Screen(model: Model, held: Holder<Model>) { Label(model); Row { println(held.value.size()) } }
@Composable fun Row(content: @Composable () -> Unit) { content() }
""")
    edits = {
        "function": (lambda t: t + "private fun hidden(x: Int) = x * 31\n", True),
        "composable": (lambda t: t + "@Composable private fun Hidden(model: Model) { Label(model) }\n", True),
        "body": (lambda t: t.replace("println(model.name)", "println(model.name + 1)"), True),
        "unstable": (lambda t: t.replace("    fun size", "    private var count = 0\n    fun size"), False),
        "unstable list": (lambda t: t.replace("    fun size", "    private val all: List<String> = listOf(name)\n    fun size"), False),
        "unstable holder": (lambda t: t.replace("Holder<T>(val value: T)", "Holder<T>(val value: T) { private var last: T? = null }"), False),
    }
    m = Machine(work / "compose-callers", base)
    m.build(m.copy(source, "main"), "--once")
    for name, (edit, expected) in edits.items():
        job = Machine(work / f"compose-{name}", base)
        shutil.copytree(m.store / "actions", job.store / "actions")
        root, clean = job.copy(m.folder / "main", "root"), job.copy(m.folder / "main", "clean")
        for r in (root, clean):
            write(r, model, edit((r / model).read_text()))
        report, apk = job.build(root, "--locked")
        _, plain = job.build(clean, "--locked", TANDOOR_CACHE="off")
        got = ":app kotlin" in restored(report)
        assert apk == plain and not differ(root, clean), (name, got, differ(root, clean))
        assert got == expected, (name, report["steps"])


def check_metro_callers(work, base, _):
    """Metro builds the graph of :app from classes in :core that no source of :app names."""
    source = work / "metro-source"
    write(source, "tandoor.xdl", """project {
  name "graph"
  tools { kotlin "2.4.21", androidBuildTools "36.0.0" }
  defaults [Module { java 17 }, Android { compileSdk 36, minSdk 24 }]
}""")
    write(source, "core/tandoor.xdl", 'androidLibrary {\n  namespace "sample.core"\n  metro { version "1.6.0" }\n}')
    write(source, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app", applicationId "sample.app", targetSdk 36, versionCode 1, versionName "1"
  metro { version "1.6.0" }
  dependencies { implementation [:projects.core] }
}""")
    write(source, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    core = "core/src/main/kotlin/Core.kt"
    write(source, core, """package sample.core
import dev.zacsweers.metro.*
interface Task { fun run(): Int }
@Inject class Clock { fun now() = 1 }
@ContributesIntoSet(AppScope::class) @Inject class First : Task { override fun run() = 1 }
fun other() = 2
""")
    write(source, "app/src/main/kotlin/App.kt", """package sample.app
import dev.zacsweers.metro.*
import sample.core.Task
@DependencyGraph(AppScope::class) interface AppGraph { val tasks: Set<Task> }
fun total() = createGraph<AppGraph>().tasks.sumOf { it.run() }
""")
    first = "@Inject class First : Task"
    edits = {
        "function": (lambda t: t + "private fun hidden(x: Int) = x * 31\n", True),
        "body": (lambda t: t.replace("run() = 1", "run() = 5"), True),
        "contribution": (lambda t: t + "@ContributesIntoSet(AppScope::class) @Inject class Second : Task { override fun run() = 2 }\n", False),
        "constructor": (lambda t: t.replace(first, "@Inject class First(private val clock: Clock) : Task"), False),
        "withdrawn": (lambda t: t.replace("@ContributesIntoSet(AppScope::class) @Inject class First", "@ContributesIntoSet(AppScope::class) @Inject class Other : Task { override fun run() = 3 }\n@Inject class First"), False),
        "scope": (lambda t: t.replace(first, "@SingleIn(AppScope::class) " + first), False),
        "private member": (lambda t: t.replace("run() = 1", "run() = 1\n@Inject private lateinit var clock: Clock"), False),
    }
    m = Machine(work / "metro-callers", base)
    m.build(m.copy(source, "main"), "--once")
    for name, (edit, expected) in edits.items():
        job = Machine(work / f"metro-{name}", base)
        shutil.copytree(m.store / "actions", job.store / "actions")
        root, clean = job.copy(m.folder / "main", "root"), job.copy(m.folder / "main", "clean")
        for r in (root, clean):
            write(r, core, edit((r / core).read_text()))
        report, apk = job.build(root, "--locked")
        _, plain = job.build(clean, "--locked", TANDOOR_CACHE="off")
        got = ":app kotlin" in restored(report)
        assert apk == plain and not differ(root, clean), (name, got, differ(root, clean))
        assert got == expected, (name, report["steps"])


def check_worker(work, base, source):
    """A first compiler request can reuse the Java bridge from actions alone."""
    jdk = Path(os.environ["JAVA_HOME"]) if os.environ.get("JAVA_HOME") else Path(shutil.which("javac")).resolve().parents[1]
    home = work / "worker-jdk"
    (home / "bin").mkdir(parents=True)
    for folder in (jdk, jdk / "bin"):
        for part in folder.iterdir():
            if part not in (jdk / "bin", jdk / "bin/javac"):
                (home / part.relative_to(jdk)).symlink_to(part)
    calls = work / "worker-calls"
    launcher = home / "bin/javac"
    launcher.write_text('#!/bin/sh\necho called >> "$BRIDGE_LOG"\nexec "$BRIDGE_JAVAC" "$@"\n')
    launcher.chmod(0o755)
    env = dict(JAVA_HOME=str(home), BRIDGE_LOG=str(calls), BRIDGE_JAVAC=str(jdk / "bin/javac"),
               JAVA_TOOL_OPTIONS="", _JAVA_OPTIONS="", JDK_JAVAC_OPTIONS="", JDK_JAVA_OPTIONS="")
    seed = Machine(work / "worker-seed", base, **env)
    seed.build(seed.copy(source, "base"))
    assert calls.read_text().splitlines() == ["called"]
    entry, = [p for p in seed.entries() if p.read_bytes().splitlines()[1].startswith(b"worker ")]
    blob = entry.read_bytes().splitlines()[1].split()[1].decode()

    def trial(name, compile_worker, **settings):
        job = Machine(work / f"worker-{name}", base, **env)
        shutil.copytree(seed.store / "actions", job.store / "actions")
        if name == "damage":
            bad, = [p for p in job.blobs() if p.name == blob]
            bad.write_bytes(b"short")
        root = job.copy(source, "edit")
        core = root / "core/src/main/kotlin/Core.kt"
        core.write_text(core.read_text() + "\nprivate fun workerEdit() = 1\n")
        calls.unlink(missing_ok=True)
        report, apk = job.build(root, **settings)
        assert calls.exists() == compile_worker, name
        assert any(s["step"] == ":core kotlin" and s["why"] != RESTORED for s in report["steps"])
        assert ("damaged action cache entry of Java worker" in warnings(report)) == (name == "damage")
        diagnostics = sorted(w["message"].replace(str(root), "ROOT") for w in report["warnings"]
                             if "damaged action cache entry of Java worker" not in w["message"])
        return apk, outputs(root), diagnostics

    clean = trial("clean", True, TANDOOR_CACHE="off")
    assert trial("hit", False) == clean
    assert trial("damage", True) == clean
    assert trial("options", True, JDK_JAVAC_OPTIONS="-nowarn") == clean
    launcher.write_text(launcher.read_text() + "# changed compiler\n")
    assert trial("changed", True) == clean


def check_damage(work, base, source):
    m = Machine(work / "damage", base)
    first = m.copy(source, "first")
    _, apk = m.build(first)
    keys = [p.name for p in m.entries()]
    # Every blob, and one manifest: a flipped byte, a short file, a missing one.
    for i, blob in enumerate(m.blobs()):
        data = bytearray(blob.read_bytes())
        if i % 3 == 0:
            data[len(data) // 2] ^= 1
            blob.write_bytes(data)
        elif i % 3 == 1:
            blob.write_bytes(data[:-1])
        else:
            blob.unlink()
    m.entries()[0].write_bytes(b"{}")
    second = m.copy(source, "second")
    report, again = m.build(second)
    assert again == apk and not restored(report), report["steps"]
    assert warnings(report).count("removed a damaged action cache entry") == len(EXPECTED), warnings(report)
    # They were replaced by good ones.
    assert [p.name for p in m.entries()] == keys and all(sha256(b) == b.name for b in m.blobs())
    report, again = m.build(m.copy(source, "third"))
    assert restored(report) == EXPECTED and again == apk and "damaged" not in warnings(report)
    # A cache that cannot be written costs time, not the build.
    shutil.rmtree(m.store / "actions")
    (m.store / "actions").write_text("in the way")
    report, again = m.build(m.copy(source, "fourth"))
    assert again == apk and "cannot write the action cache" in warnings(report)


def check_eviction(work, base, source):
    m = Machine(work / "eviction", base)
    empty = m.run(work, "cache", "status")
    assert (empty["entries"], empty["bytes"], empty["maxBytes"], empty["remote"]) == (0, 0, None, None)
    assert m.run(work, "cache", "gc", "--max-bytes", "0")["entries"] == 0
    first = m.copy(source, "first")
    _, apk = m.build(first)
    on_disk = lambda: sum(p.stat().st_size for p in m.entries() + m.blobs())
    full = m.run(work, "cache", "status")
    assert full["entries"] == len(EXPECTED) + sum(HINTS.values()) == len(m.entries()) and full["bytes"] == on_disk(), (full, on_disk())
    assert {k: v["entries"] for k, v in full["kinds"].items()} == {
        "aapt2": 2, "dex": 3, "javac": 2, "kotlin": 3, "link": 1, "manifest": 2, "rdex": 1, "wasm": 1, **HINTS,
    }
    # The oldest goes first, whole entries only.
    order = m.entries()
    for age, p in enumerate(order):
        os.utime(p, (1_000_000_000 + age,) * 2)
    write(m.store, "actions/tmp/left-by-a-killed-build", "x")
    none = m.run(work, "cache", "gc", "--max-bytes", str(full["bytes"]))
    assert none["evicted"] == 0 and none["bytes"] == full["bytes"] and not list((m.store / "actions/tmp").iterdir())
    some = m.run(work, "cache", "gc", "--max-bytes", str(full["bytes"] // 2))
    assert 0 < some["evicted"] < len(order) and some["bytes"] == on_disk() <= full["bytes"] // 2
    assert m.entries() == order[some["evicted"]:]
    left = m.run(work, "cache", "status")["kinds"]
    report, again = m.build(m.copy(source, "second"))
    assert again == apk and len(restored(report)) == sum(v["entries"] for k, v in left.items() if k not in HINTS), report["steps"]
    # The limit of a build, and what is out of the question.
    limit = full["bytes"] // 2
    m.build(m.copy(source, "third"), TANDOOR_CACHE_MAX_BYTES=str(limit))
    assert on_disk() <= limit and m.run(work, "cache", "status", TANDOOR_CACHE_MAX_BYTES=str(limit))["maxBytes"] == limit
    assert m.run(work, "cache", "gc", TANDOOR_CACHE_MAX_BYTES="0")["entries"] == 0 == on_disk()
    for args, env, text in [(("gc", "--max-bytes", "1", "--max-mb", "1"), {}, "either"), (("gc", "--max-mb", "x"), {}, "whole number"),
                            (("status", "--max-mb", "1"), {}, "is for tandoor cache gc"), (("gc",), {"TANDOOR_CACHE_MAX_BYTES": "1G"}, "number of bytes")]:
        assert text in json.dumps(m.run(work, "cache", *args, ok=False, **env))


@contextmanager
def server(**behaves):
    """A small cache. `behaves`: status for all requests, damage for the bytes it gives, seconds it takes."""
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def answer(self, status, body=b"", **headers):
            self.send_response(status)
            for k, v in headers.items():
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def refuse(self):
            s.seen.append((self.command, self.path, self.headers.get("Authorization")))
            time.sleep(s.behaves.get("seconds", 0))
            status = s.behaves.get("status")
            if status is None and s.behaves.get("auth") not in (None, self.headers.get("Authorization")):
                status = 401
            if status:
                self.close_connection = True
                # A server may repeat what it was sent; none of that may be printed.
                self.answer(status, str(self.headers).encode(), Location=s.behaves.get("to", "/"), Connection="close")
            return bool(status)

        def do_GET(self):
            if self.refuse():
                return
            data = s.data.get(self.path)
            if data is None:
                return self.answer(404)
            self.answer(200, s.behaves["damage"](self.path, data) if "damage" in s.behaves else data)

        def do_PUT(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            if not self.refuse():
                s.data[self.path] = body
                self.answer(201)

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as s:
        s.daemon_threads, s.data, s.seen, s.behaves = True, {}, [], behaves
        s.url = f"http://127.0.0.1:{s.server_port}/tandoor"
        threading.Thread(target=s.serve_forever, daemon=True).start()
        yield s
        s.shutdown()


def check_remote(work, base, source):
    count = len(EXPECTED)
    with server(auth=f"Bearer {TOKEN}") as s, server() as other:
        login = {"TANDOOR_REMOTE_CACHE_URL": s.url + "/", "TANDOOR_REMOTE_CACHE_TOKEN": TOKEN}
        seed = Machine(work / "seed", base)
        # Without the permission to write a build only asks.
        _, apk = seed.build(seed.copy(source, "read only"), "--locked", **login)
        assert not s.data and {m for m, _, _ in s.seen} == {"GET"} and len(s.seen) == count + HINTS["latest"]
        shutil.rmtree(seed.store / "actions")
        s.seen.clear()
        report, same = seed.build(seed.copy(source, "writes"), "--locked", TANDOOR_REMOTE_CACHE_WRITE="1", **login)
        assert same == apk and not restored(report) and "remote" not in warnings(report)
        assert sum(p.startswith("/tandoor/ac/") for p in s.data) == count + sum(HINTS.values())
        assert all(sha256_of(v) == p.rsplit("/", 1)[1] for p, v in s.data.items() if "/cas/" in p)
        assert {a for _, _, a in s.seen} == {f"Bearer {TOKEN}"}
        good = dict(s.data)

        # Another machine: nothing of its own, everything from the server.
        fresh = Machine(work / "fresh", base)
        s.seen.clear()
        report, same = fresh.build(fresh.copy(source, "first"), "--locked", **login)
        assert restored(report) == EXPECTED and same == apk, report["steps"]
        assert {m for m, _, _ in s.seen} == {"GET"}
        # Now it has them itself.
        s.seen.clear()
        report, same = fresh.build(fresh.copy(source, "second"), "--locked", **login)
        assert restored(report) == EXPECTED and same == apk and not s.seen

        _, jar = fresh.library(fresh.copy(source, "library"), "--locked", TANDOOR_CACHE="off")
        two = {":core kotlin", ":core javac"}

        def case(name, *flags, hits=frozenset(), **env):
            shutil.rmtree(fresh.store / "actions", ignore_errors=True)
            s.seen.clear()
            report, same = fresh.library(fresh.copy(source, name), "--locked", *flags, **{**login, **env})
            assert same == jar and restored(report) == set(hits), (name, report["steps"])
            return warnings(report)

        # --offline does not even open a connection.
        assert "remote" not in case("offline", "--offline", TANDOOR_REMOTE_CACHE_WRITE="1") and not s.seen
        assert "remote" not in case("off", TANDOOR_CACHE="off") and not s.seen
        # Nothing damaged is used, whichever part it is, and the build puts good data in its place.
        flip = lambda _, d: d[:-1] + bytes([d[-1] ^ 1])
        s.data = {p: d if "/ac/" in p else flip(p, d) for p, d in good.items()}
        said = case("damaged bytes", TANDOOR_REMOTE_CACHE_WRITE="1")
        assert said.count("the remote action cache has damaged data") == 2, said
        assert case("mended", hits=two) == case("undamaged", TANDOOR_CACHE="off")
        s.behaves["damage"] = lambda p, d: flip(p, d) if "/ac/" in p else d
        assert case("damaged manifests").count("the remote action cache has damaged data") == 2
        # A whole, correct entry of another action.
        some = next(d for p, d in good.items() if "/ac/" in p and b"wasm" in d[:80])
        s.behaves["damage"] = lambda p, d: some if "/ac/" in p else d
        assert case("mixed up").count("damaged data") == 2
        del s.behaves["damage"]

        # A redirect would carry the token to somebody else.
        s.behaves.update(status=302, to=other.url)
        said = case("redirect", TANDOOR_REMOTE_CACHE_WRITE="1")
        assert "redirects are not followed" in said and said.count("remote action cache") == 1 and not other.seen
        s.behaves.pop("to")
        # A server in trouble is asked no more after the first steps noticed, and named once.
        for status in (500, 503, 403):
            s.behaves["status"] = status
            said = case(f"HTTP {status}", TANDOOR_REMOTE_CACHE_WRITE="1")
            assert f"HTTP {status}" in said and said.count("remote action cache") == 1, said
            assert not any(m == "PUT" for m, _, _ in s.seen)
        del s.behaves["status"]
        said = case("wrong token", TANDOOR_REMOTE_CACHE_TOKEN="hunter2-wrong")
        assert "refuses the credentials" in said
        s.behaves["auth"] = "Basic bWU6aHVudGVyMg=="
        s.data = good
        case("basic", hits=two, TANDOOR_REMOTE_CACHE_TOKEN="", TANDOOR_REMOTE_CACHE_USER="me", TANDOOR_REMOTE_CACHE_PASSWORD="hunter2")
        s.behaves["seconds"] = 30
        assert "did not answer in time" in case("slow")
        del s.behaves["seconds"]
        # What would send a login or a program in the clear is refused before anything is sent.
        s.seen.clear()
        for env, text in [({"TANDOOR_REMOTE_CACHE_URL": "http://cache.example"}, "must use https"),
                          ({"TANDOOR_REMOTE_CACHE_URL": "https://me:hunter2@cache.example"}, "without credentials"),
                          ({"TANDOOR_REMOTE_CACHE_USER": "me"}, "set either"), ({"TANDOOR_REMOTE_CACHE_WRITE": "maybe"}, "must be 1 or 0")]:
            assert text in json.dumps(fresh.run(fresh.folder / "first", "build", "--once", "--locked", ok=False, **{**login, **env}))
        info = fresh.run(work, "cache", "status", **login)["remote"]
        assert info == {"host": "127.0.0.1", "write": False, "authenticated": True} and not s.seen


def sha256_of(data):
    import hashlib
    return hashlib.sha256(data).hexdigest()


def check_seeds(work, base, source):
    """Fresh output directories must never trust damaged Kotlin or D8 state."""
    machine = Machine(work / "seeds", base)
    root = machine.copy(source, "project")
    for i in range(105):
        write(root, f"app/src/main/kotlin/C{i}.kt", f"package sample.app\nclass C{i} {{ fun number() = {i} }}\n")
    machine.build(root)
    for i in (1, 2):
        shutil.rmtree(root / ".tandoor")
        write(root, "app/src/main/kotlin/C0.kt", f"package sample.app\nclass C0 {{ fun number() = {i} }}\n")
        if i == 2:
            for kind, folder in [("kotlin", "kotlin"), ("dex", "dex-classes")]:
                seed, = (machine.store / "seeds" / kind).iterdir()
                victim = next(f for f in (seed / folder).rglob("*") if f.is_file() and "C50" in f.name)
                victim.unlink()
        report, apk = machine.build(root)
        seeded = {s["step"] for s in report["steps"] if "from local seed" in s["why"]}
        assert seeded == ({":app kotlin", ":app dex"} if i == 1 else set()), report["steps"]
        shutil.rmtree(root / ".tandoor")
        assert machine.build(root, TANDOOR_CACHE="off")[1] == apk, "Seeded and clean APKs differ"


def check_secrets(work, base, source):
    """The process that stays gets the token, but no tool that it starts, and no build file."""
    with server(auth=f"Bearer {TOKEN}") as s:
        m = Machine(work / "secrets", base, CI="", TANDOOR_REMOTE_CACHE_URL=s.url, TANDOOR_REMOTE_CACHE_TOKEN=TOKEN, TANDOOR_REMOTE_CACHE_WRITE="1")
        root = m.copy(source, "root")
        config = root / "app/tandoor.xdl"
        config.write_text(config.read_text().replace('versionName "1"', 'versionName "1"\n  buildConfig [T: { env "TANDOOR_REMOTE_CACHE_TOKEN", otherwise "none" }]'))
        try:
            report = m.run(root, "build", "--locked")
            assert len(s.data) and {a for _, _, a in s.seen} == {f"Bearer {TOKEN}"}, report
            text = (root / ".tandoor/debug/app/generated/java/sample/app/BuildConfig.java").read_text()
            assert '"none"' in text, text
            pid = (root / ".tandoor/debug/worker.pid").read_text()
            shown = subprocess.run(["ps", "eww", "-p", pid], text=True, capture_output=True).stdout
            assert "tandoor.Worker" in shown and "hunter2" not in shown
        finally:
            subprocess.run([tandoor_bin(), "stop"], cwd=root, env=tandoor_env(m.env), check=True)
        assert ZipFile(report["apk"]).read("assets/config") == b"one"


def release_project(root):
    """Everything that a build for users can restore: R8, L8, Compose reports and mapping, profiles, and one plain library."""
    write(root, "tandoor.xdl", """project {
  name "released"
  tools { kotlin "2.4.21", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}""")
    write(root, "ui/tandoor.xdl", 'androidLibrary { namespace "sample.ui" }')
    write(root, "ui/src/main/res/values/strings.xml", '<resources><string name="title">Title</string></resources>')
    write(root, "ui/src/main/kotlin/Ui.kt", "package sample.ui\nclass Ui { fun title() = R.string.title }\n")
    write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app", applicationId "sample.app", targetSdk 36
  versionCode 1, versionName "1"
  desugaring "com.android.tools:desugar_jdk_libs:2.1.5"
  buildTypes [
    release: { minify true, shrinkResources true, signing :debug, keepRules [:androidOptimize, "rules.pro"] }
    slim: { signing :debug, fallbacks [:release] }
  ]
  compose { addLibraries false, reports true, metrics true }
  dependencies { implementation [:projects.ui, "androidx.compose.runtime:runtime:1.11.4"] }
}""")
    write(root, "app/rules.pro", "# -include in a comment is no file\n-keep class sample.app.Kept { *; }\n")
    write(root, "app/src/main/baseline-prof.txt", "Lsample/app/Main;\nHSPLsample/app/Main;->**(**)**\n")
    write(root, "app/src/main/AndroidManifest.xml", """<manifest xmlns:android="http://schemas.android.com/apk/res/android">
  <application android:label="@string/title"><activity android:name=".Main" android:exported="true"/></application></manifest>""")
    write(root, "app/src/main/kotlin/Main.kt", """package sample.app
import android.app.Activity
import android.os.Bundle
import androidx.compose.runtime.Composable
class Main : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        title = getString(sample.ui.Ui().title()) + java.time.Instant.now().plus(java.time.Duration.ofDays(3)) + Helper().text()
    }
}
class Helper { fun text() = "one" }
class Kept { fun unused() = 1 }
class Gone { fun unused() = 2 }
@Composable fun Screen() { Title("x") }
@Composable fun Title(text: String) { println(text) }
""")


RELEASE = {":ui resources", ":ui manifest", ":ui kotlin", ":app manifest", ":app link", ":app kotlin",
           ":app profile rules", ":app shrink", ":app library dex", ":app compose mapping", ":app profile"}


def check_release(work, base, _):
    """The slow steps of a release come back in another folder without a JVM, and never when something they read changed."""
    m = Machine(work / "release", base)
    source = m.folder / "source"
    source.mkdir()
    release_project(source)
    m.build(source, "--variant", "release", TANDOOR_CACHE="off")   # writes the lock

    def fresh(name, *flags, variant="release", edit=None, **env):
        root = m.copy(source, name)
        if edit:
            file, old, new = edit
            was = (root / file).read_text()
            assert old in was
            write(root, file, was.replace(old, new))
        report, apk = m.build(root, "--variant", variant, *FLAGS, *flags, **env)
        return root, report, apk

    def same(a, b, variant="release"):
        x, y = ({k: v for k, v in tree(r / ".tandoor" / variant).items()} for r in (a, b))
        assert x == y, sorted(n for n in x.keys() | y.keys() if x.get(n) != y.get(n))

    def only_actions():
        """As on a new CI machine. What the store holds outside the actions is never copied into them."""
        for part in m.store.iterdir():
            if part.name not in ("actions", "files"):
                shutil.rmtree(part) if part.is_dir() else part.unlink()

    only_actions()
    first, report, apk = fresh("first")
    assert not restored(report), report["steps"]
    assert not (HINTS.keys() | {"worker"}) & m.run(work, "cache", "status")["kinds"].keys()
    # The number of threads is no part of a key, because it must not change a result.
    plain, _, expected = fresh("plain", TANDOOR_CACHE="off", TANDOOR_THREADS="1")
    assert apk == expected
    same(first, plain)
    second, report, again = fresh("a/longer/way/to/second")
    assert again == expected and restored(report) == RELEASE, restored(report) ^ RELEASE
    same(second, plain)
    assert list((second / ".tandoor/release/app/compose").iterdir()), "no Compose reports"
    only_actions()
    third, report, again = fresh("third")
    assert again == expected and restored(report) == RELEASE, report["steps"]
    same(third, plain)
    for root in (second, third):
        assert not (root / ".tandoor/release/worker.pid").exists(), "a restored release started the JVM"

    # An edit runs what reads it, and gives what a build without the cache gives.
    edits = [
        ("app/src/main/kotlin/Main.kt", '"one"', '"two"', {":app kotlin", ":app shrink"}, True),
        ("app/rules.pro", "sample.app.Kept", "sample.app.Gone", {":app shrink"}, True),
        ("app/src/main/baseline-prof.txt", "HSPL", "PL", {":app profile rules", ":app shrink", ":app profile"}, False),
        ("ui/src/main/kotlin/Ui.kt", "class Ui", "fun unused() = 1\nclass Ui", {":ui kotlin", ":app kotlin"}, False),
        ("ui/src/main/res/values/strings.xml", ">Title", ">Other", {":ui resources", ":app link", ":app shrink"}, True),
    ]

    def check(i):
        *edit, runs, changes = edits[i]
        edited, report, apk = fresh(f"edited{i}", edit=edit)
        clean, _, wanted = fresh(f"clean{i}", edit=edit, TANDOOR_CACHE="off")
        assert apk == wanted and not runs & restored(report), (edit, report["steps"])
        assert not changes or apk != expected, edit
        same(edited, clean)

    with ThreadPoolExecutor(2) as pool:
        list(pool.map(check, range(len(edits))))
    _, report, again = fresh("undone")
    assert again == expected and restored(report) == RELEASE

    # R8 may read files that a rule names. No key has them, so nothing of that is kept.
    more = m.folder / "more.pro"
    rules = (source / "app/rules.pro").read_text()
    write(source, "app/rules.pro", rules + f"-include {more}\n")
    for i, name in enumerate(["Helper", "Gone"]):
        more.write_text(f"-keep class sample.app.{name} {{ *; }}\n")
        root, report, _ = fresh(f"included{i}")
        assert ":app shrink" not in restored(report)
        assert f"sample.app.{name} -> sample.app.{name}:" in (root / ".tandoor/release/app/mapping.txt").read_text()
    write(source, "app/rules.pro", rules)

    # Without R8.
    m.build(source, "--variant", "slim", TANDOOR_CACHE="off")
    slim, report, apk = fresh("slim", variant="slim")
    assert ":app one dex" not in restored(report)
    again, report, other = fresh("slim-again", variant="slim")
    clean, _, expected = fresh("slim-clean", variant="slim", TANDOOR_CACHE="off", TANDOOR_THREADS="1")
    assert apk == other == expected and {":app one dex", ":app library dex", ":app profile"} <= restored(report), report["steps"]
    same(again, clean, "slim")


if __name__ == "__main__":
    for name in [n for n in os.environ if n.startswith("TANDOOR_") and n != "TANDOOR_STORE"]:
        del os.environ[name]
    os.environ["CI"] = "1"
    # Several builds run side by side.
    os.environ.update(TANDOOR_THREADS="4", TANDOOR_HEAP="1g")
    checks = [check_remote, check_edits, check_callers, check_compose_callers, check_metro_callers, check_workspaces, check_snapshots, check_worker, check_eviction, check_damage, check_secrets, check_seeds, check_release]
    # Names on the command line choose some of them.
    checks = [c for c in checks if not sys.argv[1:] or c.__name__.removeprefix("check_") in sys.argv[1:]]
    with tempfile.TemporaryDirectory() as folder:
        work = Path(folder).resolve()
        source = work / "source"
        source.mkdir()
        project(source)
        # Converts the libraries once and writes the lock. The stores of the checks begin with that, never with actions.
        downloads = Path(os.environ.pop("TANDOOR_STORE", Path.home() / ".cache/tandoor")) / "files"
        base = Machine(work / "base", None)
        if downloads.is_dir():
            (base.store / "files").symlink_to(downloads.resolve(), target_is_directory=True)
        base.build(source, "--once", TANDOOR_CACHE="off")
        base.library(source, TANDOOR_CACHE="off")
        assert not (base.store / "actions").exists()
        shutil.rmtree(source / ".tandoor")
        with ThreadPoolExecutor(3) as pool:
            running = {pool.submit(c, work, base.store, source): c.__name__ for c in checks}
            for done in as_completed(running):
                name = running[done].removeprefix("check_")
                if done.exception():
                    print(f"{name} FAILED", flush=True)
                    pool.shutdown(wait=False, cancel_futures=True)
                done.result()
                print(f"{name} passed", flush=True)
    print(f"{len(checks)} checks of the action cache passed.")
