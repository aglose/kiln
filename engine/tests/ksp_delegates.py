"""Edit modules whose generated wrappers delegate to interfaces, and compare every class with a clean build."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")
os.environ["TANDOOR_KOTLIN_FANOUT"] = "1"

# The order says where Kotlin read an interface: a class file does not list
# properties and functions in the order of the source.
API = """package edits.lib
interface Api : Parent {
    fun zebra(): String
    val middle: Int
    fun apple(x: Helper): Int
    var yak: String
    fun mango(): Int = 5
    val banana: Long
}
"""
PARENT = """package edits.lib
interface Parent {
    fun walnut(): Int
    val cherry: String
    fun almond(): Int
}
"""
PROVIDER = """package custom
import com.google.devtools.ksp.processing.*
import com.google.devtools.ksp.symbol.KSAnnotated

class Provider : SymbolProcessorProvider {
    override fun create(environment: SymbolProcessorEnvironment) = object : SymbolProcessor {
        var done = false
        override fun process(resolver: Resolver): List<KSAnnotated> {
            if (!done) {
                val name = resolver.getAllFiles().first().packageName.asString()
                environment.codeGenerator.createNewFile(Dependencies(false), name, "Wrapper").bufferedWriter().use {
                    it.write("package $name\\n@IMPORT@@METRO@class Wrapper(x: @TYPE@, val helper: Helper) : Api by x { fun v(): Int { return helper.value().toInt() } }\\n")
                }
                done = true
            }
            return emptyList()
        }
    }
}
"""

# Kotlin takes what Metro generates for a file it has to compile for changed.
INJECTED = "@dev.zacsweers.metro.Inject "
CONTRIBUTED = "@dev.zacsweers.metro.ContributesIntoSet(dev.zacsweers.metro.AppScope::class) " + INJECTED
REAL = """package edits.lib
@dev.zacsweers.metro.Inject class Real : @API@ {
    override fun zebra(): String = ""
    override val middle: Int = 1
    override fun apple(x: @X@): Int = 1
    override var yak: String = ""
    override val banana: Long = 1
    override fun walnut(): Int = 1
    override val cherry: String = ""
    override fun almond(): Int = 1
}
"""


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def helper(value=1, more="", type="Int"):
    return f"package edits.lib\nclass Helper {{\n    fun value(): {type} {{ return {value} }}\n{more}}}\n"


def project(root, metro, external, contributed=True, *, upstream=False):
    write(root / "tandoor.xdl", """project {
  name "delegates"
  tools { kotlin "2.4.21", ksp "2.3.12" }
  defaults [Module { java 11 }]
}
""")
    plugin = '  metro { version "1.6.0" }\n' if metro else ""
    dependency = "low" if upstream else "api" if external else None
    implementation = f"    implementation [:projects.{dependency}]\n" if dependency else ""
    write(root / "lib/tandoor.xdl", f"""jvmLibrary {{
{plugin}  dependencies {{
{implementation}    ksp [:projects.codegen]
  }}
}}
""")
    write(root / "codegen/tandoor.xdl", """jvmLibrary {
  dependencies { implementation ["com.google.devtools.ksp:symbol-processing-api:2.3.12"] }
}
""")
    write(root / "codegen/src/main/resources/META-INF/services/com.google.devtools.ksp.processing.SymbolProcessorProvider",
          "custom.Provider\n")
    write(root / "codegen/src/main/kotlin/Provider.kt",
          PROVIDER.replace("@IMPORT@", "import edits.`api`.Api\\n" if external else "")
          .replace("@METRO@", (CONTRIBUTED if contributed else INJECTED) if metro else "").replace("@TYPE@", "Real" if metro else "Api"))
    src = root / "lib/src/main/kotlin"
    write(src / "Helper.kt", helper())
    write(src / "Other.kt", "package edits.lib\nclass Other { fun text(): String = \"other\" }\n")
    # Something without annotations that no edit concerns.
    write(src / "Plain.kt", "package edits.lib\nclass Plain { fun size(): Int { return listOf(1).size } }\n")
    # A comment or a string matching a delegate name must not pull this
    # source into an otherwise unrelated incremental compile.
    write(src / "Doc.kt", '''package edits.lib
/** See interface Api for details. */
class Doc { val text = "interface Parent" }
''')
    if metro and not external:
        # Neither source has any lookups of its own. One can witness
        # unlocated plugin reads without asking for both.
        write(src / "Empty0.kt", "")
        write(src / "Empty1.kt", "")
    if metro:
        write(src / "Other.kt", '''package edits.lib
@dev.zacsweers.metro.Inject class Other {
    fun text(): String = "other"
    data class Result(val value: String) {
        override fun toString(): String = "nested"
    }
}
''')
        write(src / "Graph.kt", """package edits.lib
import dev.zacsweers.metro.DependencyGraph
import dev.zacsweers.metro.Inject
@Inject class Greeting
@DependencyGraph(dev.zacsweers.metro.AppScope::class) interface AppGraph { val greeting: Greeting; val all: @ALL@
    @dev.zacsweers.metro.Provides fun helper(): Helper = Helper() }
""".replace("@ALL@", "Set<@API@>" if contributed else "Wrapper").replace("@API@", "edits.api.Api" if external else "Api"))
        write(src / "Real.kt", REAL.replace("@API@", "edits.api.Api" if external else "Api")
              .replace("@X@", "Int" if external else "Helper"))
    if external:
        api = root / "api/src/main/kotlin"
        write(root / "api/tandoor.xdl", "jvmLibrary {}\n")
        text = API.replace("edits.lib", "edits.api").replace("x: Helper", "x: Int")
        write(api / "Api.kt", text)
        write(api / "Parent.kt", PARENT.replace("edits.lib", "edits.api"))
        return src, api / "Api.kt"
    write(src / "Api.kt", API)
    write(src / "Parent.kt", PARENT)
    if metro and contributed:
        # Independent of the generated wrapper's interface closure.
        # When Direct changes, adding Manual.kt also adds a second delegate.
        write(src / "Manual.kt", API.replace("Api", "Manual").replace("Parent", "ManualParent")
              + "class Nested(x: Secondary) : Secondary by x\n")
        write(src / "Secondary.kt", PARENT.replace("Parent", "Secondary"))
        write(src / "ManualParent.kt", PARENT.replace("Parent", "ManualParent"))
        write(src / "Counter.kt", "package edits.lib\nclass Counter { fun value(): Int = 1 }\n")
        write(src / "Direct.kt", """package edits.lib
class Direct(x: Manual) : Manual by x {
    fun score(): Int { return 1 }
    fun read(counter: Counter): Int = counter.value().toInt()
}
""")
    return src, src / "Api.kt"


def build(root, label):
    result = subprocess.run(["tandoor", "build", ":lib", "--json"], cwd=root, stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise RuntimeError(result.stdout[:4000])
    why = {s["step"]: s["why"] for s in json.loads(result.stdout)["steps"]}
    print(f"{label:28} {why.get(':lib kotlin', 'not compiled')}", flush=True)
    out = root / ".tandoor"
    files = {}
    for module in (("lib", "low") if (root / "low").exists() else ("lib",)):
        folder, = out.glob(f"*/{module}")
        for p in [folder / "names", *(folder / "kotlin").rglob("*.class")]:
            files[str(p.relative_to(out))] = hashlib.sha256(p.read_bytes()).hexdigest()
    assert any(p.endswith("/Wrapper.class") for p in files), sorted(files)
    return why, files


def graph_time(root):
    return [p.stat().st_mtime_ns for p in root.glob(".tandoor/**/AppGraph.class")]


def check(root, metro, external, contributed=True):
    src, api = project(root, metro, external, contributed)
    if metro and contributed and not external:
        # The star adds an extension with a more specific receiver only Shadow uses.
        write(src / "Ui.kt", "package edits.ui\nfun String.roundCorners() = Unit\nfun String?.isNullOrBlank() = false\n")
        sheet = "package edits.lib\nimport edits.ui.roundCorners\nfun String.show() { run { roundCorners() } }\n"
        shadow = sheet.replace("show()", "shadow()").replace("roundCorners()", "roundCorners(); isNullOrBlank()")
        write(src / "Sheet.kt", sheet)
        write(src / "Shadow.kt", shadow)
        # Only one of these public functions has a generated caller.
        message = src / "Message.kt"
        source = """package edits.lib
fun message(option: Int? = null): String = option.toString()
fun used(option: Int? = null): String = option.toString()
"""
        write(message, source)
        provider = root / "codegen/src/main/kotlin/Provider.kt"
        write(provider, provider.read_text().replace(".first()", '.first { it.fileName == "Helper.kt" }')
              .replace("fun v(): Int", "fun read(): String = used(); fun v(): Int"))
    name = ("metro" if metro else "plain") + (" external" if external else " local") + ("" if contributed else " injected")
    build(root, name)
    reordered = api.read_text().replace("    fun zebra(): String\n", "").replace(
        "    val banana: Long\n", "    val banana: Long\n    fun zebra(): String\n")
    edits = [("body", src / "Helper.kt", helper(2)),
             ("body again", src / "Helper.kt", helper(3))]
    if metro and contributed and not external:
        other = src / "Other.kt"
        edited = source.replace("message(option: Int", "message(option: Long")
        edits[1:1] = [
            ("wildcard", src / "Sheet.kt", sheet.replace("edits.ui.roundCorners", "edits.ui.*")),
            ("shadowed extension", src / "Shadow.kt", shadow.replace("edits.ui.roundCorners", "edits.ui.*")),
            ("independent signature", message, edited),
            ("generated caller", message, edited.replace("used(option: Int", "used(option: Long")),
            ("nested literal", other, other.read_text().replace('"nested"', '"changed"')),
            ("literal after restart", other, other.read_text().replace('"nested"', '"again"')),
        ]
        direct = src / "Direct.kt"
        edits.append(("body of handwritten delegate", direct, direct.read_text().replace("return 1", "return 2")))
        counter = src / "Counter.kt"
        edits.append(("implicit handwritten delegate", counter, counter.read_text().replace(": Int", ": Long")))
    # The wrapper mentions this class, so Kotlin compiles it again.
    edits.append(("signature", src / "Helper.kt", helper(3, "    fun more(): Int { return 1 }\n")))
    # Kotlin finds out that the wrapper is affected after a first round without it.
    edits.append(("signature the wrapper uses", src / "Helper.kt", helper(3, type="Long")))
    if metro and contributed:
        graph = src / "Graph.kt"
        edits += [("signature again", src / "Helper.kt", helper(4, "    fun more(x: Int): Int { return x }\n")),
                  ("graph", graph, graph.read_text().replace("class Greeting", "class Greeting(val other: Other) { }")),
                  ("injected function", graph, graph.read_text().replace(
                      "class Greeting", "class Greeting(val other: Other) { fun text(): String { return other.text() } }")),
                  ("signature after graph", src / "Helper.kt", helper(5))]
    if not metro:
        if not external:
            edits.append(("supertype", src / "Parent.kt", PARENT.replace("    fun walnut", "    fun aaa(): Int\n    fun walnut")))
    if not external:
        # When a dependency only reorders its members, nothing above it is compiled, see GAPS.md.
        edits.append(("order of the interface", api, reordered))
    done = []
    for label, file, text in edits:
        if label == "literal after restart":
            subprocess.run(["tandoor", "stop"], cwd=root, check=True)
        if label == "signature" and metro and external:
            # An unrelated API edit advances the dependency snapshot without
            # recompiling the library. Its next signature edit still needs
            # the fingerprints and IC evidence from the last actual compile.
            write(api, api.read_text() + "\nfun unrelated(): Int = 1\n")
            why, _ = build(root, f"{name}, lookup skip")
            assert ":api kotlin" in why and ":lib kotlin" not in why, why
        write(file, text)
        before = graph_time(root)
        doc, = root.glob(".tandoor/*/lib/kotlin/edits/lib/Doc.class")
        doc_time = doc.stat().st_mtime_ns
        why, files = build(root, f"{name}, {label}")
        reason = why.get(":lib kotlin")
        assert reason, why
        if label == "implicit handwritten delegate":
            assert "full compilation after Kotlin delegation check" in reason, reason
        if label in ("wildcard", "shadowed extension", "independent signature", "generated caller"):
            report = json.loads((root / ".tandoor/why.json").read_text())
            fanout = next(s["fanout"] for s in report["modules"][":lib"] if s["step"] == ":lib kotlin")
            if label in ("wildcard", "independent signature"):
                assert "reused unchanged contributions" in reason, reason
                assert fanout["rounds"] == [2] and fanout["generated"] == 0, fanout
                assert fanout["requested"] == 2 and fanout["added"] == 1, fanout
            else:
                assert fanout["mode"] == "retry", fanout
        if metro and contributed and not external and label in ("nested literal", "literal after restart", "body again"):
            report = json.loads((root / ".tandoor/why.json").read_text())
            fanout = next(s["fanout"] for s in report["modules"][":lib"] if s["step"] == ":lib kotlin")
            if label == "body again":
                # Ordinary IC must catch up with the last isolated source.
                assert fanout["mode"] == "incremental" and fanout["requested"] == body_roots + 1, fanout
            else:
                assert fanout["mode"] == "isolated" and fanout["compiled"] == fanout["requested"] == 1, fanout
                assert fanout["generated"] == fanout["added"] == 0 and "rounds" not in fanout, fanout
                assert graph_time(root) == before
        if metro and not external and label in ("body", "signature"):
            report = json.loads((root / ".tandoor/why.json").read_text())
            step = next(s for s in report["modules"][":lib"] if s["step"] == ":lib kotlin")
            fanout = step["fanout"]
            limit = 4 if label == "body" else 5
            assert fanout["mode"] == "incremental" and fanout["compiled"] <= limit, fanout
            assert fanout["requested"] < limit, fanout
            # Only the contributed wrapper is forced back into a body edit.
            if label == "body":
                body_roots = fanout["requested"]
                assert fanout["generated"] == int(contributed), fanout
        if metro and label.startswith("body"):
            assert graph_time(root) == before, "a body edit reached the graph"
        if not metro and label.startswith("body"):
            assert doc.stat().st_mtime_ns == doc_time, "delegation reached a comment or string"
        if label.startswith(("body", "signature", "injected")) or not metro:
            assert "full compilation" not in reason, reason
        done.append((label, {f: f.read_text() for f in root.glob("*/src/main/kotlin/*.kt")}, files))
    for label, sources, files in done:
        for f, text in sources.items():
            write(f, text)
        shutil.rmtree(root / ".tandoor")
        clean = build(root, f"clean {name}, {label}")[1]
        different = sorted(p for p in files.keys() | clean.keys() if files.get(p) != clean.get(p))
        assert not different, (name, label, different)


def downstream(root):
    # A single changed package member reaches one plain caller in a library
    # with a generated delegated wrapper and two local interface sources.
    src, _ = project(root, True, False, upstream=True)
    write(src / "Downstream.kt", "package edits.lib\nfun read(): String = edits.low.message()\n")
    write(root / "low/tandoor.xdl", 'jvmLibrary { metro { version "1.6.0" } }\n')
    low = root / "low/src/main/kotlin"
    write(low / "Entry.kt", f"package edits.low\n{CONTRIBUTED}class Entry : Runnable {{ override fun run() = Unit }}\n")
    write(low / "Graph.kt", """package edits.low
import dev.zacsweers.metro.*
@DependencyGraph(AppScope::class) interface Graph { val all: Set<Runnable> }
""")
    write(low / "Empty.kt", "")
    write(low / "Reader.kt", "package edits.low\nfun reader(): String = message()\n")
    message = low / "Message.kt"
    original = "package edits.low\nfun message(option: Int? = null): String = option.toString()\n"
    write(message, original)
    _, before = build(root, "upstream baseline")
    write(message, original.replace("Int?", "Long?"))
    why, files = build(root, "upstream signature")
    report = json.loads((root / ".tandoor/why.json").read_text())
    for module in (":low", ":lib"):
        step = module + " kotlin"
        fanout = next(s["fanout"] for s in report["modules"][module] if s["step"] == step)
        assert "reused unchanged contributions" in why[step], (why[step], fanout)
        assert fanout["mode"] == "incremental" and fanout["generated"] == 0, fanout
        if module == ":low":
            assert fanout["rounds"] == [2, 3], fanout
        else:
            assert fanout["rounds"] in ([2], [3]) and fanout["additional"] == 1, fanout
    reader, = [p for p in files if p.endswith("/DownstreamKt.class")]
    assert before[reader] != files[reader], "the caller must use the new default argument descriptor"
    shutil.rmtree(root / ".tandoor")
    _, clean = build(root, "clean upstream signature")
    different = sorted(p for p in files.keys() | clean.keys() if files.get(p) != clean.get(p))
    assert not different, different


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--keep", type=Path, help="use this new folder and leave it in place")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        base = args.keep or Path(temp)
        root = base / "downstream"
        root.mkdir(parents=True)
        try:
            downstream(root)
        finally:
            subprocess.run(["tandoor", "stop"], cwd=root, check=True)
        for case in ((False, False), (False, True), (True, False), (True, True), (True, False, False)):
            root = base / "".join(str(int(x)) for x in case)
            root.mkdir(parents=True)
            try:
                check(root, *case)
            finally:
                subprocess.run(["tandoor", "stop"], cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


main()
