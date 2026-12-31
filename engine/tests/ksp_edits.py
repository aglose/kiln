"""Build a Room + Metro app, time edits and compare every output with a clean build."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def project(root, count):
    write(root / "tandoor.xdl", """project {
  name "edits"
  defaultVariant "debug"
  tools { kotlin "2.4.21", ksp "2.3.12", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "edits.app"
  applicationId "edits.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildTypes [debug: { unsigned true }]
  metro { version "1.6.0" }
  dependencies {
    implementation ["androidx.room:room-runtime:2.8.5"]
    ksp ["androidx.room:room-compiler:2.8.5"]
  }
}
""")
    main = root / "app/src/main"
    write(main / "AndroidManifest.xml",
          '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application/></manifest>')
    src = main / "kotlin"
    write(src / "Graph.kt", """package edits.app
import dev.zacsweers.metro.DependencyGraph
import dev.zacsweers.metro.Inject
@Inject class Greeting
@DependencyGraph interface AppGraph { val greeting: Greeting }
""")
    for n in range(count):
        write(src / f"Item{n}.kt", f"package edits.app\nclass Item{n} {{ fun number(): Int = {n} }}\n")
    return src / "Data.kt"


def data(value, table="items", result="Int", block=0):
    return f"""package edits.app
import androidx.room.*
@Entity(tableName = "{table}")
data class Item(@PrimaryKey val id: Int)
@Database(entities = [Item::class], version = 1, exportSchema = false)
abstract class Store : RoomDatabase()
fun value(): {result} = {value}
fun other(): Int {{ return {block} }}
"""


def build(root, label, *flags, expect=None):
    start = time.monotonic()
    result = subprocess.run(["tandoor", "build", "--json", *flags], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    elapsed = time.monotonic() - start
    if result.returncode:
        raise RuntimeError(result.stdout[:4000])
    report = json.loads(result.stdout)
    if expect:
        assert any(s["step"] == ":app kotlin" and expect in s["why"]
                   for s in report["steps"]), (label, report["steps"])
    if label == "custom block":
        assert any(s["step"] == ":app kotlin" and "module-wide Metro lookups" in s["why"]
                   for s in report["steps"]), report["steps"]
    if label == "external block":
        assert any(s["step"] == ":app kotlin" and "full compilation" not in s["why"]
                   and "restored" not in s["why"] for s in report["steps"]), report["steps"]
    if label == "custom undo" and not os.getenv("CI"):
        assert any(s["step"] == ":app kotlin" and s["why"] == "restored previous Kotlin outputs"
                   for s in report["steps"]), report["steps"]
    steps = {s["step"]: s["seconds"] for s in report["steps"]}
    restored = any(s["why"] == "restored previous KSP outputs" for s in report["steps"])
    if restored:
        steps["restore"] = steps.pop(":app ksp")
    print(f"{label:16} {elapsed:.3f}s  KSP {steps.get(':app ksp', 0):.3f}s  "
          f"Kotlin {steps.get(':app kotlin', 0):.3f}s" + ("  restored" if restored else ""), flush=True)
    out = root / ".tandoor/debug/app"
    files = [p for part in ("ksp", "kotlin", "javac") for p in (out / part).rglob("*") if p.is_file()]
    assert any("Store_Impl" in p.name for p in files)
    # Metro reads without a source location must match for every source,
    # even on a body edit that skips KSP and leaves the graph file alone.
    files.extend([out / "names", Path(report["apk"])])
    return elapsed, steps, {str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).digest() for p in files}


def custom_processor(root, source):
    # A project processor can inspect text that isn't part of a Kotlin signature.
    provider = root / "codegen"
    write(source.parent / "Api.kt", """package edits.app
interface Api { val priority: Int; fun render(): String }
""")
    write(provider / "tandoor.xdl", """jvmLibrary {
  dependencies { implementation ["com.google.devtools.ksp:symbol-processing-api:2.3.12"] }
}
""")
    write(provider / "src/main/resources/META-INF/services/com.google.devtools.ksp.processing.SymbolProcessorProvider",
          "custom.Provider\n")
    write(provider / "src/main/kotlin/Provider.kt", """package custom
import com.google.devtools.ksp.processing.*
import com.google.devtools.ksp.symbol.KSAnnotated
import java.io.File

class Provider : SymbolProcessorProvider {
    override fun create(environment: SymbolProcessorEnvironment) = object : SymbolProcessor {
        var done = false
        override fun process(resolver: Resolver): List<KSAnnotated> {
            if (!done) {
                val file = resolver.getAllFiles().first { it.fileName == "Data.kt" }
                val value = File(file.filePath).readText().substringAfter("return ").substringBefore(" }")
                environment.codeGenerator.createNewFile(Dependencies(false, file), "edits.app", "Generated")
                    .bufferedWriter().use {
                        it.write("package edits.app; const val generated = $value; class Wrapper(x: Api) : Api by x")
                    }
                done = true
            }
            return emptyList()
        }
    }
}
""")
    config = root / "app/tandoor.xdl"
    write(config, config.read_text().replace("ksp [", "ksp [:projects.codegen, "))
    write(source, data(1))
    _, _, first = build(root, "custom processor")
    flags = ["--locked", "--offline"]
    write(source, data(1, block=2))
    _, steps, edited = build(root, "custom block", *flags)
    assert ":app ksp" in steps
    assert any(p.endswith("/Generated.kt") and first[p] != edited[p] for p in first)
    write(source, data(1))
    _, steps, restored = build(root, "custom undo", *flags)
    assert "restore" in steps and restored == first
    write(source, data(1, block=2))
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "custom clean", *flags)[2] == edited

    # A wrapper whose only delegate is an imported dependency always sees the
    # binary form of that interface. The generated wrapper itself stays fixed.
    api = source.parent / "Api.kt"
    write(root / "api/tandoor.xdl", "jvmLibrary {}\n")
    write(root / "api/src/main/kotlin/Api.kt", api.read_text().replace("edits.app", "edits.api"))
    api.unlink()
    # Exercise delegation alone. The custom processor changes generated source,
    # which would independently invalidate Metro lookup reuse.
    (source.parent / "Graph.kt").unlink()
    without_metro = config.read_text().replace('  metro { version "1.6.0" }', '')
    write(config, without_metro.replace("implementation [", "implementation [:projects.api, "))
    processor = provider / "src/main/kotlin/Provider.kt"
    write(processor, processor.read_text().replace(
        "package edits.app; const val generated = $value; class Wrapper(x: Api) : Api by x",
        "package edits.app\\nimport edits.api.Api\\nclass Wrapper(x: Api) : Api by x { "
        "val cache: List<Int> by lazy { emptyList() } }"))
    build(root, "external delegate")
    write(source, data(1, block=3))
    _, steps, edited = build(root, "external block", *flags)
    assert ":app ksp" in steps
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "external clean", *flags)[2] == edited

    # A project processor without a contract might inspect dependency bodies.
    # Each new version must run it, even with the same ABI.
    dependency = root / "api/src/main/kotlin/Api.kt"
    base = dependency.read_text()
    def revision(value):
        write(dependency, base + f'\nfun marker(): String = "{value}"\n')
    revision("one")
    assert ":app ksp" in build(root, "dependency one", *flags)[1]
    revision("two")
    _, steps, two = build(root, "dependency two", *flags)
    assert ":app ksp" in steps
    revision("three")
    assert ":app ksp" in build(root, "dependency three", *flags)[1]
    revision("two")
    _, steps, undo = build(root, "dependency undo", *flags)
    assert "restore" in steps and undo == two
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "dependency clean", *flags)[2] == undo

    # This processor reads local text, but only needs binary declarations
    # from dependencies. Room shares the KSP invocation and must opt in too.
    original = config.read_text()
    def declare(providers):
        write(config, original.replace("androidApplication {",
              "androidApplication {\n  kspDeclarationProviders " + json.dumps(providers)))

    declare(["custom.Provider"])
    assert ":app ksp" in build(root, "partial contract")[1]
    revision("four")
    assert ":app ksp" in build(root, "missing provider", *flags)[1]

    declare(["custom.Provider", "androidx.room.RoomKspProcessor$Provider"])
    assert ":app ksp" in build(root, "all providers")[1]
    revision("five")
    _, steps, skipped = build(root, "declared body", *flags)
    assert ":api kotlin" in steps and ":app ksp" not in steps
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "declared clean", *flags)[2] == skipped
    write(source, data(1, block=4))
    assert ":app ksp" in build(root, "local text", *flags)[1]
    write(dependency, dependency.read_text() + "class Added\n")
    assert ":app ksp" in build(root, "binary API", *flags)[1]
    write(processor, processor.read_text().replace("cache: List<Int>", "cache: List<Long>"))
    assert ":app ksp" in build(root, "processor edit", *flags)[1]
    write(config, original)
    assert ":app ksp" in build(root, "remove contract")[1]

    # With no contract the processor can legitimately observe method code.
    # Make this observable in the generated source as well as the step log.
    binary = root / ".tandoor/debug/api/kotlin/edits/api/ApiKt.class"
    template = processor.read_text()
    reader = template.replace(
        "val value = ", f"val code = File({json.dumps(str(binary))}).readBytes().contentHashCode()\n"
        "                val value = ").replace("val cache:", "val code = $code; val cache:")
    write(processor, reader)
    revision("six")
    _, steps, six = build(root, "bytecode reader", *flags)
    assert ":app ksp" in steps
    revision("seven")
    _, steps, seven = build(root, "untrusted body", *flags)
    assert ":app ksp" in steps
    assert any(p.endswith("/Generated.kt") and six[p] != seven[p] for p in six)
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "bytecode clean", *flags)[2] == seven

    # No contract. Both the project provider and Room must qualify. A binary
    # declaration change is observable, while an implementation change isn't.
    def symbol_reader(expression):
        original = next(line.strip() for line in template.splitlines() if "val value =" in line)
        return template.replace(original, "val value = " + expression).replace(
            "val cache:", "val generated = $value; val cache:")

    symbols = symbol_reader(
        'if (resolver.getClassDeclarationByName(resolver.getKSNameFromString("edits.api.Added")) == null) 0 else 1')
    # A local class has no exported shape. Keep its row unchanged while
    # changing a class-like string in another file in the same dependency.
    write(dependency.parent / "Local.kt", """package edits.api
fun local(): Any = object {}
""")
    revision("edits.api.Before")
    write(processor, symbols)
    assert ":app ksp" in build(root, "auto detect", *flags)[1]
    revision("edits.api.After")
    _, steps, body_edit = build(root, "auto body", *flags)
    assert ":api kotlin" in steps and ":app ksp" not in steps and "restore" not in steps
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "auto clean", *flags)[2] == body_edit
    write(dependency, dependency.read_text() + "class Added\n")
    _, steps, added = build(root, "auto binary API", *flags)
    assert ":app ksp" in steps
    assert any(p.endswith("/Generated.kt") and body_edit[p] != added[p] for p in body_edit)
    write(source, data(1, block=5))
    _, steps, block = build(root, "auto local block", *flags)
    assert ":app kotlin" in steps and ":app ksp" not in steps and "restore" not in steps
    assert block != added
    write(source, data(2, block=5))
    _, steps, expression = build(root, "auto local expr", *flags)
    assert ":app kotlin" in steps and ":app ksp" not in steps and "restore" not in steps
    assert expression != block
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "local clean", *flags)[2] == expression
    write(source, data(2, block=5, table="changed"))
    assert ":app ksp" in build(root, "local annotation", *flags)[1]
    write(source, data(2, block=5))
    assert "restore" in build(root, "local undo", *flags)[1]
    write(source, data(2, block=6))
    assert ":app ksp" not in build(root, "after undo", *flags)[1]

    # Keep the qualified import, changing just its local name and call.
    plain = data(2, block=6).replace("import androidx.room.*",
        "import androidx.room.*\nimport java.lang.StringBuilder") + "fun make(): Any { return StringBuilder() }\n"
    write(source, plain)
    assert ":app ksp" in build(root, "new import", *flags)[1]
    write(source, plain.replace("lang.StringBuilder", "lang.StringBuilder as Builder")
                       .replace("return StringBuilder()", "return Builder()"))
    _, steps, aliased = build(root, "body alias", *flags)
    assert ":app kotlin" in steps and ":app ksp" not in steps and "restore" not in steps
    shutil.rmtree(root / ".tandoor/debug")
    assert build(root, "alias clean", *flags)[2] == aliased

    # A symbol-only processor can inspect declarations inside a function.
    # It still qualifies for binary reuse, but must rerun on a local edit.
    nested = symbol_reader(
        'file.declarations.filterIsInstance<com.google.devtools.ksp.symbol.KSFunctionDeclaration>()'
        '.first { it.simpleName.asString() == "other" }.declarations.count()')
    write(processor, nested)
    assert ":app ksp" in build(root, "local reader", *flags)[1]
    write(source, data(2, block=7))
    assert ":app ksp" in build(root, "reader block", *flags)[1]
    write(dependency, dependency.read_text().replace('"edits.api.After"', '"another"'))
    _, steps, _ = build(root, "reader binary", *flags)
    assert ":api kotlin" in steps and ":app ksp" not in steps and "restore" not in steps

    # Skipping a warning-producing invocation would lose its diagnostic.
    write(processor, symbols.replace("val value = ", 'environment.logger.warn("check body", file)\n                val value = '))
    assert ":app ksp" in build(root, "processor warns", *flags)[1]
    write(source, data(2, block=8))
    assert ":app ksp" in build(root, "keep warning", *flags)[1]

    # A helper on a branch that never runs still rules out automatic reuse.
    write(processor.parent / "Helper.kt", f"""package custom
object Helper {{
    fun read() = java.io.File({json.dumps(str(binary))}).readBytes().contentHashCode()
}}
""")
    write(processor, symbols.replace("val value = ", "val value = if (file.fileName.isEmpty()) Helper.read() else "))
    assert ":app ksp" in build(root, "add helper", *flags)[1]
    revision("nine")
    assert ":app ksp" in build(root, "remove Added", *flags)[1]
    revision("ten")
    assert ":app ksp" in build(root, "hidden reader", *flags)[1]

    # Class literals are common. Loading classes by name is different, even
    # when there are no references to java.io or java.lang.reflect.
    write(processor, symbols.replace("val value = ",
        'if (file.fileName.isEmpty()) Class.forName(file.fileName)\n                val value = '))
    assert ":app ksp" in build(root, "dynamic load", *flags)[1]
    revision("eleven")
    assert ":app ksp" in build(root, "reflective body", *flags)[1]


def run(root, args):
    source = project(root, args.files)
    if args.custom:
        return custom_processor(root, source)
    write(source, data(0))
    build(root, "initial")
    app = root / ".tandoor/debug/app"
    graph_class = app / "kotlin/edits/app/AppGraph.class"
    graph_time = graph_class.stat().st_mtime_ns
    partial = "incremental Kotlin for Metro body edit"
    full = "full compilation for module-wide Metro lookups"
    outside = "incremental Kotlin for an edit outside Metro"
    flags = ["--locked", "--offline"]
    assert not build(root, "unchanged", *flags)[1]
    edits = [("warmup", data(1), False)]
    edits.extend(("expression", data(i + 2), False) for i in range(args.rounds))
    edits += [("block", data(args.rounds + 1, block=1), False),
              ("signature", data(4, result="Long"), True),
              ("annotation", data(4, result="Long", table="renamed"), True)]
    expected = []
    times = []
    for label, text, ksp in edits:
        write(source, text)
        expect = (outside if label == "signature" else full if ksp else partial) if args.check_steps else None
        elapsed, steps, outputs = build(root, label, *flags, expect=expect)
        assert ":app kotlin" in steps
        if args.check_steps:
            assert (":app ksp" in steps) == ksp, (label, steps)
            if not ksp:
                assert graph_class.stat().st_mtime_ns == graph_time, label
        if label == "expression":
            times.append(elapsed)
        expected.append((label, text, outputs))
    print(f"expression median {statistics.median(times):.3f}s", flush=True)
    if args.check_steps:
        _, signature, original = expected[-2]
        _, annotation, renamed = expected[-1]
        assert any("/ksp/" in p and original[p] != renamed.get(p) for p in original)
        write(source, signature)
        _, steps, outputs = build(root, "undo", *flags)
        assert "restore" in steps and outputs == original
        # A damaged previous result must not be restored on redo.
        next((app / "ksp-previous/ksp").rglob("Store_Impl.kt")).unlink()
        write(source, annotation)
        _, steps, outputs = build(root, "damaged history", *flags)
        assert ":app ksp" in steps and outputs == renamed
        next((app / "ksp").rglob("Store_Impl.kt")).unlink()
        _, steps, outputs = build(root, "missing output", *flags)
        assert ":app ksp" in steps and outputs == renamed
        # Change a literal after breaking the evidence. No partial compile can
        # start from this state, even if the compiler cache itself is present.
        (app / "names").write_bytes(b"bad")
        damaged = data(4, result="Long", table="renamed", block=2)
        write(source, damaged)
        _, _, repaired = build(root, "damaged lookups", *flags, expect=full)
        expected.append(("damaged lookups", damaged, repaired))
        # Removing the graph retires shared reads even in untouched files.
        graph = source.parent / "Graph.kt"
        original_graph = graph.read_text()
        write(graph, "package edits.app\nclass Greeting\n")
        _, _, retired = build(root, "remove graph", *flags, expect=full)
        assert not graph_class.exists()
        shutil.rmtree(root / ".tandoor/debug")
        assert build(root, "clean without graph", *flags)[2] == retired
        write(graph, original_graph)
        assert build(root, "add graph", *flags, expect=full)[2] == repaired
    for label, text, outputs in expected:
        write(source, text)
        shutil.rmtree(root / ".tandoor/debug")
        _, _, clean = build(root, "clean " + label, *flags)
        assert outputs == clean, (label, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", type=int, default=300)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--custom", action="store_true", help="exercise a source-reading project processor")
    parser.add_argument("--check-steps", action="store_true")
    args = parser.parse_args()
    if args.custom:
        # Each delegate fixture owns its output tree and compiler server.
        env = os.environ.copy()
        env.pop("TANDOOR_OUT", None)
        subprocess.run([sys.executable, "-u", Path(__file__).with_name("ksp_delegates.py")], env=env, check=True)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        os.environ["TANDOOR_OUT"] = str(root / ".tandoor")
        try:
            run(root, args)
        finally:
            subprocess.run(["tandoor", "stop"], cwd=root, check=True)
