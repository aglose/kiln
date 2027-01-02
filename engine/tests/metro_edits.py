"""Time incremental Metro builds and compare every module and APK with clean builds."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def project(root, count, *, compose=False):
    write(root / "tandoor.xdl", """project {
  name "metro"
  defaultVariant "debug"
  tools { kotlin "2.4.21", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    write(root / "core/tandoor.xdl", """androidLibrary {
  namespace "demo.core"
  metro { version "1.6.0" }
}
""")
    features = [f"feature{n}" for n in range(4)]
    for name in features:
        write(root / name / "tandoor.xdl", f"""androidLibrary {{
  namespace "demo.{name}"
  metro {{ version "1.6.0" }}
  dependencies {{ implementation [:projects.core] }}
}}
""")
    deps = ", ".join(f":projects.{name}" for name in features)
    options = ', options ["interop-include-javax-annotations": "true"]' if compose else ""
    plugin = "\n  compose { addLibraries false }" if compose else ""
    if compose:
        deps += ', "androidx.compose.runtime:runtime:1.11.4"'
    write(root / "app/tandoor.xdl", f"""androidApplication {{
  namespace "demo.app"
  applicationId "demo.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildTypes [debug: {{ unsigned true }}]
  metro {{ version "1.6.0"{options} }}{plugin}
  dependencies {{ implementation [:projects.core, {deps}] }}
}}
""")
    main = root / "app/src/main"
    write(main / "AndroidManifest.xml",
          '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application/></manifest>')
    entries = []
    for i in range(count):
        feature = features[i % len(features)]
        write(root / feature / f"src/main/kotlin/Service{i}.kt", f"""package demo.{feature}
import dev.zacsweers.metro.Inject
import demo.core.Repository
@Inject class Service{i}(private val repo: Repository) {{
    fun label(): String = repo.value().toString()
}}
""")
        write(main / f"kotlin/Screen{i}.kt", f"""package demo.app
import dev.zacsweers.metro.Inject
import demo.{feature}.Service{i}
@Inject class Screen{i}(private val service: Service{i}) {{
    fun title(): String = "Screen {i}: " + service.label()
}}
""")
        entries.append(f"    val screen{i}: Screen{i}\n")
    return """package demo.app
import dev.zacsweers.metro.DependencyGraph
@DependencyGraph interface AppGraph {
""" + "".join(entries) + "}\n"


def edit(root, graph, app, core, result, clock, banner):
    write(root / "app/src/main/kotlin/Graph.kt", graph + f'fun banner(): String = "Banner {banner}"\n')
    write(root / "app/src/main/kotlin/Title.kt", f"""package demo.app
fun title(): String = "Welcome {app}"
""")
    write(root / "core/src/main/kotlin/Repository.kt", f"""package demo.core
import dev.zacsweers.metro.Inject
@Inject class Clock
@Inject class OtherClock
@Inject class Repository(val clock: {clock}) {{
    fun value(): {result} = {core}
}}
""")


def build(root, label, *flags, check_restore=False, diagnostics=False):
    start = time.monotonic()
    proc = subprocess.run(["tandoor", "build", "--json", *flags], cwd=root,
                          stdout=subprocess.PIPE, text=True)
    elapsed = time.monotonic() - start
    if proc.returncode:
        raise RuntimeError(proc.stdout[:4000])
    report = json.loads(proc.stdout)
    assert report["ok"] and not report["signed"]
    steps = {s["step"]: s["seconds"] for s in report["steps"]}
    compiled = {k.split()[0]: t for k, t in steps.items() if k.endswith(" kotlin")}
    restored = any(s["why"] == "restored previous Kotlin outputs" for s in report["steps"])
    if check_restore and label in ("app body", "warmup"):
        assert any(s["step"] == ":app kotlin" and "incremental Kotlin for Metro body edit" in s["why"]
                   for s in report["steps"]), report["steps"]
    if check_restore:
        assert restored == (label in ("app undo", "app redo")), (label, steps)
    detail = " ".join(f"{k} {t:.3f}" for k, t in compiled.items())
    print(f"{label:20} {elapsed:.3f}s  {detail}" + ("  restored" if restored else ""), flush=True)
    out = root / ".tandoor/debug"
    files = [p for d in out.glob("*/kotlin") for p in d.rglob("*") if p.is_file()]
    versions = json.loads((out / "state.json").read_text())["outs"]
    for name, version in versions.items():
        if name.endswith(" kotlin"):
            if version["classes"]:
                files.append(out / "classes" / version["classes"])
            if version["snap"]:
                files.append(Path(version["snap"]))
    files.extend(out.glob("*/names"))
    files.append(Path(report["apk"]))
    outputs = {str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).digest() for p in files}
    if diagnostics:
        outputs["warnings"] = sorted((w for w in report["warnings"] if w.get("file")), key=lambda w: w["file"])
    return elapsed, compiled, outputs


def run(root, args):
    graph = project(root, args.files)
    state = (0, 0, "Int", "Clock", 0)
    edit(root, graph, *state)
    _, modules, _ = build(root, "initial")
    assert len(modules) == 6
    flags = ["--locked", "--offline"]
    assert not build(root, "unchanged", *flags)[1]
    edits = [("warmup", (1, *state[1:]))]
    for i in range(args.rounds):
        app = i + 2
        edits.extend([("app body", (app, *state[1:])),
                      ("app graph file", (app, *state[1:4], app)),
                      ("app undo", (app, *state[1:])),
                      ("core body", (app, app, *state[2:]))])
        result = "Long" if state[2] == "Int" else "Int"
        clock = "OtherClock" if state[3] == "Clock" else "Clock"
        edits.append(("core ABI", (app, app, result, state[3], 0)))
        state = (app, app, result, clock, 0)
        edits.append(("core graph", state))
    if args.check_steps:
        # A source undo on an altered class path is a miss even if only the
        # body changed and Kotlin gives that dependency the same ABI snapshot.
        new = (state[0], state[1] + 1, *state[2:])
        edits.extend([("graph change", (*state[:4], 100)),
                      ("changed class path", new),
                      ("graph change", (*new[:4], 101)),
                      ("app undo", new),
                      ("app redo", (*new[:4], 101)),
                      ("after redo", (*new[:4], 102))])
    expected = []
    times = {}
    previous = None
    for label, inputs in edits:
        edit(root, graph, *inputs)
        if args.check_steps and label == "app redo":
            # A restore must remove obsolete files and recover missing state.
            at = root / ".tandoor/debug/app"
            (at / "names").unlink()
            shutil.rmtree(at / "ic")
            write(at / "kotlin/demo/app/Stale.class", "damaged")
        elapsed, compiled, outputs = build(root, label, *flags, check_restore=args.check_steps)
        if label == "changed class path":
            assert set(compiled) == {":core", ":app"}, compiled
        if label == "core body":
            assert set(compiled) == {":core"}, compiled
        if label == "core ABI":
            assert all(f":feature{i}" in compiled for i in range(4)), compiled
        if label == "core graph":
            assert ":app" in compiled and any(
                p.endswith("/AppGraph$Impl.class") and previous[p] != outputs[p] for p in outputs)
        previous = outputs
        times.setdefault(label, []).append(elapsed)
        expected.append((label, inputs, outputs))
    for label, samples in times.items():
        print(f"{label} median {statistics.median(samples):.3f}s", flush=True)
    for label, inputs, outputs in expected:
        edit(root, graph, *inputs)
        shutil.rmtree(root / ".tandoor/debug")
        _, modules, clean = build(root, "clean " + label, *flags, check_restore=True)
        assert len(modules) == 6
        assert outputs == clean, (label, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)][:10])


def contributions(root):
    """A plain edit must leave the plugin's contribution set intact for the next edit."""
    project(root, 4, compose=True)
    src = root / "app/src/main/kotlin"
    graph = """package demo.app
import dev.zacsweers.metro.*
@DependencyGraph(AppScope::class) interface AppGraph { val entries: Set<Runnable> }
"""
    for i in range(8):
        write(src / f"Entry{i}.kt", f"""package demo.app
import dev.zacsweers.metro.*
@ContributesIntoSet(AppScope::class) @Inject class Entry{i} : Runnable {{
    override fun run() {{ println("entry") }}
}}
""")
    edit(root, graph, 0, 0, "Int", "Clock", 0)
    write(src / "Reader.kt", "package demo.app\nfun read(): String = title()\n")
    write(src / "PlainWarn.kt", 'package demo.app\nfun warn() { println("plain".toString()) }\n')
    entry = src / "Entry0.kt"
    title = src / "Title.kt"
    # A file with only shared plugin reads can witness their omission.
    write(src / "Empty.kt", "")
    write(src / "Divider.kt", "package demo.ui\nclass Divider(val label: String)\n")
    adapter = src / "Adapter.kt"
    def imported(alias):
        suffix = f" as {alias}" if alias else ""
        return f"""package demo.app
import demo.ui.Divider{suffix}
class Adapter {{
    fun make(label: String): Any {{ return {alias or "Divider"}(label) }}
}}
"""
    write(adapter, imported(""))
    original = entry.read_text()
    warned = original.replace('println("entry")', 'println("entry".toString())')
    write(entry, warned)
    _, _, initial = build(root, "contributions", diagnostics=True)
    assert any(w["file"].endswith("Entry0.kt") for w in initial["warnings"])
    assert any(w["file"].endswith("PlainWarn.kt") for w in initial["warnings"])
    plugin_dir = root / ".tandoor/debug/app/ic/caches-jvm/compilerPluginFiles"

    def table():
        return {p.name: hashlib.sha256(p.read_bytes()).digest() for p in plugin_dir.iterdir() if p.is_file()}

    first_table = table()
    assert "sources-referenced-by-plugins.tab" in first_table
    flags = ["--locked", "--offline"]
    expected = []
    for label, value, annotated in [
        ("plain", 1, False), ("undo", 0, False), ("redo", 1, False),
        ("restart", 2, False), ("annotated", 2, True),
        ("post-annotation", 3, True), ("signature", 4, True), ("post-signature", 5, True),
        ("annotated caller", 5, True), ("signature with annotated caller", 6, True),
        ("remove contribution", 6, True), ("after removal", 7, True),
    ]:
        arg = "arg: Long = 0" if value >= 6 else "arg: Int = 0" if value >= 4 else ""
        write(title, f'package demo.app\nfun title({arg}): String = "Welcome {value}"\n')
        if label == "restart":
            subprocess.run(["tandoor", "stop"], cwd=root, check=True)
        text = warned.replace("entry", "edited") if annotated else warned
        if "caller" in label:
            text = text.replace('println("edited".toString())', 'println(title())')
        if label in ("remove contribution", "after removal"):
            text = original.replace("@ContributesIntoSet(AppScope::class) ", "")
        write(entry, text)
        _, _, outputs = build(root, label, *flags, diagnostics=True)
        if label not in ("undo", "redo"):
            expected.append((label, title.read_text(), text, adapter.read_text(), outputs))
        if not annotated:
            assert table() == first_table, label
        if label == "remove contribution":
            assert any(p.endswith("AppGraph$Impl.class") and outputs[p] != expected[-2][-1][p] for p in outputs)
            continue
        steps = json.loads((root / ".tandoor/why.json").read_text())["modules"][":app"]
        step = next(s for s in steps if s["step"] == ":app kotlin")
        if label in ("undo", "redo"):
            assert step["why"] == "restored previous Kotlin outputs", step
            assert outputs == (initial if label == "undo" else expected[0][-1]), label
            continue
        fanout = step["fanout"]
        if label == "signature with annotated caller":
            assert fanout["mode"] == "retry", step
            continue
        assert fanout["mode"] == "incremental", step
        if label in ("annotated", "annotated caller"):
            assert fanout["compiled"] >= 8, step
        elif label == "signature":
            assert "reused unchanged contributions" in step["why"], step
            assert fanout["rounds"] == [2, 3] and fanout["compiled"] == 3, step
        else:
            assert fanout["rounds"] == [1] and fanout["compiled"] == 1, step
    for label, alias in [("alias", "RowDivider"), ("rename alias", "LineDivider")]:
        write(adapter, imported(alias))
        _, _, outputs = build(root, label, *flags, diagnostics=True)
        steps = json.loads((root / ".tandoor/why.json").read_text())["modules"][":app"]
        step = next(s for s in steps if s["step"] == ":app kotlin")
        assert step["fanout"]["mode"] == "incremental" and step["fanout"]["rounds"] == [2], step
        assert "reused unchanged contributions" in step["why"], step
        stats = step["fanout"]
        assert (stats["requested"], stats["added"], stats["additional"]) == (2, 1, 0), step
        expected.append((label, title.read_text(), entry.read_text(), adapter.read_text(), outputs))
    for label, text, contribution, adapted, outputs in expected:
        write(adapter, adapted)
        write(title, text)
        write(entry, contribution)
        shutil.rmtree(root / ".tandoor/debug")
        _, _, clean = build(root, "clean " + label, *flags, diagnostics=True)
        assert outputs == clean, (label, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)][:10])

    # An annotated source uses a disposable compiler cache. Check both
    # the diagnostic and a subsequent edit after restarting the server.
    conversion = src / "Conversion.kt"
    source = """package demo.app
import dev.zacsweers.metro.AppScope
import dev.zacsweers.metro.Inject
import dev.zacsweers.metro.ContributesIntoSet
@ContributesIntoSet(AppScope::class) @Inject class RealConversion : Runnable {
    fun convert(title: String?): String { return title?.lowercase() ?: "" }
    override fun run() = Unit
}
"""
    write(conversion, source)
    build(root, "conversion base", *flags)
    write(conversion, source.replace("lowercase()", "toString()"))
    _, _, warning = build(root, "isolated call", *flags, diagnostics=True)
    steps = json.loads((root / ".tandoor/why.json").read_text())["modules"][":app"]
    step = next(s for s in steps if s["step"] == ":app kotlin")
    assert step["fanout"]["mode"] == "isolated" and step["fanout"]["rounds"] == [2], step
    assert any(w["file"].endswith("Conversion.kt") for w in warning["warnings"])
    subprocess.run(["tandoor", "stop"], cwd=root, check=True)
    write(adapter, imported("OtherDivider"))
    _, _, after = build(root, "refresh call", *flags, diagnostics=True)
    for alias, outputs in [("LineDivider", warning), ("OtherDivider", after)]:
        write(adapter, imported(alias))
        shutil.rmtree(root / ".tandoor/debug")
        _, _, clean = build(root, "clean " + alias, *flags, diagnostics=True)
        assert outputs == clean, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)][:10]

    # Only the dependency changes. Kotlin should find the plain downstream
    # reader independently, alongside one unchanged lookup witness.
    middle = root / "feature0/src/main/kotlin/Message.kt"
    def message(typ):
        return f'package demo.middle\nfun message(option: {typ}? = null): String = option.toString()\n'
    write(middle, message("Int"))
    write(src / "Message.kt", "package demo.app\nfun message(): String = demo.middle.message()\n")
    build(root, "dependency base", *flags)
    for typ in ("Long", "Float", "Short"):
        if typ == "Short":
            write(src / "Entry1.kt", original.replace("Entry0", "Entry1")
                  .replace('println("entry")', 'println(demo.middle.message())'))
            build(root, "add annotated reader", *flags)
        before = table()
        write(middle, message(typ))
        _, _, outputs = build(root, "dependency " + typ, *flags, diagnostics=True)
        steps = json.loads((root / ".tandoor/why.json").read_text())["modules"][":app"]
        step = next(s for s in steps if s["step"] == ":app kotlin")
        if typ == "Short":
            assert "reused unchanged contributions" not in step["why"], step
        else:
            assert "reused unchanged contributions" in step["why"] and table() == before, step
            assert step["fanout"]["rounds"] == [2] and step["fanout"]["additional"] == 1, step
        shutil.rmtree(root / ".tandoor/debug")
        _, _, clean = build(root, "clean dependency " + typ, *flags, diagnostics=True)
        assert outputs == clean, (typ, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)][:10])


def delegate_witness(root):
    """Recompiling an unchanged delegate against binary interfaces can reorder methods."""
    project(root, 4, compose=True)
    src = root / "app/src/main/kotlin"
    edit(root, """package demo.app
import dev.zacsweers.metro.*
@DependencyGraph(AppScope::class) interface AppGraph { val entries: Set<Runnable> }
""", 0, 0, "Int", "Clock", 0)
    (src / "Title.kt").unlink()
    write(src / "Api.kt", """package demo.app
import dev.zacsweers.metro.*
interface Api { fun zebra(): String; val middle: Int; fun apple(): Int }
@Inject class Real : Api {
    override fun zebra() = ""
    override val middle = 1
    override fun apple() = 2
}
@ContributesIntoSet(AppScope::class) @Inject class Entry : Runnable { override fun run() = Unit }
""")
    # The only other source without annotations would look like a witness.
    write(src / "Direct.kt", "package demo.app\nclass Direct(x: Real) : Api by x\n")
    adapter = src / "Adapter.kt"
    text = """package demo.app
import demo.feature0.Service0
fun make(repo: demo.core.Repository): Any { return Service0(repo) }
"""
    write(adapter, text)
    build(root, "delegate baseline")
    write(adapter, text.replace("Service0\n", "Service0 as First\n").replace("Service0(repo)", "First(repo)"))
    _, _, outputs = build(root, "alias beside delegate", "--locked", "--offline")
    shutil.rmtree(root / ".tandoor/debug")
    _, _, clean = build(root, "clean delegate", "--locked", "--offline")
    assert outputs == clean, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)]


def factory_witness(root):
    """A graph factory call can change bytecode without changing a single lookup."""
    write(root / "tandoor.xdl", """project {
  name "factory"
  defaultVariant "debug"
  tools { kotlin "2.5.0", androidBuildTools "36.0.0" }
}
""")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "demo.app"
  applicationId "demo.app"
  java 11
  compileSdk 36
  minSdk 28
  targetSdk 36
  versionCode 1
  versionName "1"
  buildTypes [debug: { unsigned true }]
  metro { version "1.6.1" }
}
""")
    main = root / "app/src/main"
    write(main / "AndroidManifest.xml", "<manifest><application/></manifest>")
    src = main / "kotlin"
    write(src / "Graph.kt", """package demo.app
import dev.zacsweers.metro.DependencyGraph
@DependencyGraph interface Graph {
    @DependencyGraph.Factory interface Factory { fun create(): Graph }
}
""")
    write(src / "Use.kt", """package demo.app
import dev.zacsweers.metro.createGraphFactory
class Use {
    val graph by lazy { createGraphFactory<Graph.Factory>().create() }
}
""")
    write(src / "Reader.kt", "package demo.app\nfun read(): String = message()\n")

    def message(typ, body):
        write(src / "Message.kt", f'package demo.app\nfun message(x: {typ}? = null): String = "{body}" + x\n')

    def check_clean(label):
        _, _, edited = build(root, label, "--locked", "--offline")
        subprocess.run(["tandoor", "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor/debug")
        _, _, clean = build(root, "clean " + label, "--locked", "--offline")
        assert edited == clean, [p for p in edited.keys() | clean.keys() if edited.get(p) != clean.get(p)]

    message("Int", "old")
    _, _, original = build(root, "factory baseline")
    message("Int", "new")
    _, _, body = build(root, "factory body", "--locked", "--offline")
    apk, = (p for p in original if p.endswith(".apk"))
    assert body[apk] != original[apk]
    message("Int", "old")
    assert original == build(root, "factory undo", "--locked", "--offline")[2]
    message("Long", "old")
    check_clean("factory witness")

    # Also cover the graph caller as a direct edit and as a reader
    # added by Kotlin during a later round of signature invalidation.
    caller = src / "Use.kt"
    text = caller.read_text() + 'fun label() = "old" + message()\n'
    write(caller, text)
    build(root, "factory reader", "--locked", "--offline")
    write(caller, text.replace('"old"', '"new"'))
    check_clean("factory direct")
    # Re-seed the server after the one-shot control.
    shutil.rmtree(root / ".tandoor/debug")
    build(root, "factory reader baseline", "--locked", "--offline")
    message("Float", "old")
    check_clean("factory reader signature")


@contextmanager
def workspace():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        os.environ["TANDOOR_OUT"] = str(root / ".tandoor")
        try:
            yield root
        finally:
            subprocess.run(["tandoor", "stop"], cwd=root, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", type=int, default=120)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--check-steps", action="store_true", help="check undo, redo and cache misses")
    args = parser.parse_args()
    os.environ.pop("CI", None)  # Exercise the warm server, including in CI.
    with workspace() as root:
        run(root, args)
    if args.check_steps:
        os.environ["TANDOOR_KOTLIN_FANOUT"] = "1"
        with workspace() as root:
            contributions(root)
        with workspace() as root:
            delegate_witness(root)
        with workspace() as root:
            factory_witness(root)
