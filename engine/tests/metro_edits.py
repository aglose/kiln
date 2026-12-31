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


def build(root, label, *flags, check_restore=False):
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
            files.extend([out / "classes" / version["classes"], Path(version["snap"])])
    files.extend(out.glob("*/names"))
    files.append(Path(report["apk"]))
    return elapsed, compiled, {str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).digest() for p in files}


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
    write(src / "Reader.kt", "package demo.app\nfun read() = title()\n")
    entry = src / "Entry0.kt"
    title = src / "Title.kt"
    original = entry.read_text()
    build(root, "contributions")
    flags = ["--locked", "--offline"]
    expected = []
    for label, value, annotated in [
        ("plain", 1, False), ("again", 2, False), ("annotated", 2, True),
        ("post-annotation", 3, True), ("signature", 4, True), ("post-signature", 5, True),
    ]:
        arg = "arg: Int = 0" if value >= 4 else ""
        write(title, f'package demo.app\nfun title({arg}): String = "Welcome {value}"\n')
        write(entry, original.replace("entry", "edited") if annotated else original)
        _, _, outputs = build(root, label, *flags)
        steps = json.loads((root / ".tandoor/why.json").read_text())["modules"][":app"]
        step = next(s for s in steps if s["step"] == ":app kotlin")
        fanout = step["fanout"]
        assert fanout["mode"] == "incremental", step
        if label in ("annotated", "signature"):
            assert fanout["compiled"] >= 8, step
        else:
            assert fanout["rounds"] == [1] and fanout["compiled"] == 1, step
        expected.append((label, title.read_text(), entry.read_text(), outputs))
    for label, text, contribution, outputs in expected:
        write(title, text)
        write(entry, contribution)
        shutil.rmtree(root / ".tandoor/debug")
        _, _, clean = build(root, "clean " + label, *flags)
        assert outputs == clean, (label, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)][:10])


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
