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
                    it.write("package $name\\n@IMPORT@class Wrapper(x: Api, val helper: Helper) : Api by x\\n")
                }
                done = true
            }
            return emptyList()
        }
    }
}
"""


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def helper(value=1, more=""):
    return f"package edits.lib\nclass Helper {{\n    fun value(): Int {{ return {value} }}\n{more}}}\n"


def project(root, metro, external):
    write(root / "tandoor.xdl", """project {
  name "delegates"
  tools { kotlin "2.4.21", ksp "2.3.12" }
  defaults [Module { java 11 }]
}
""")
    plugin = '  metro { version "1.6.0" }\n' if metro else ""
    implementation = "    implementation [:projects.api]\n" if external else ""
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
          PROVIDER.replace("@IMPORT@", "import edits.`api`.Api\\n" if external else ""))
    src = root / "lib/src/main/kotlin"
    write(src / "Helper.kt", helper())
    write(src / "Other.kt", "package edits.lib\nclass Other { fun text(): String = \"other\" }\n")
    if metro:
        write(src / "Other.kt", (src / "Other.kt").read_text().replace("class Other", "@dev.zacsweers.metro.Inject class Other"))
        write(src / "Graph.kt", """package edits.lib
import dev.zacsweers.metro.DependencyGraph
import dev.zacsweers.metro.Inject
@Inject class Greeting
@DependencyGraph interface AppGraph { val greeting: Greeting }
""")
    if external:
        api = root / "api/src/main/kotlin"
        write(root / "api/tandoor.xdl", "jvmLibrary {}\n")
        text = API.replace("edits.lib", "edits.api").replace("x: Helper", "x: Int")
        write(api / "Api.kt", text)
        write(api / "Parent.kt", PARENT.replace("edits.lib", "edits.api"))
        return src, api / "Api.kt"
    write(src / "Api.kt", API)
    write(src / "Parent.kt", PARENT)
    return src, src / "Api.kt"


def build(root, label):
    result = subprocess.run(["tandoor", "build", ":lib", "--json"], cwd=root, stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise RuntimeError(result.stdout[:4000])
    why = {s["step"]: s["why"] for s in json.loads(result.stdout)["steps"]}
    print(f"{label:28} {why.get(':lib kotlin', 'not compiled')}", flush=True)
    out = root / ".tandoor"
    files = {str(p.relative_to(out)): hashlib.sha256(p.read_bytes()).hexdigest()
             for p in out.rglob("*.class") if "/lib/kotlin/" in str(p)}
    assert any(p.endswith("/Wrapper.class") for p in files), sorted(files)
    return why, files


def check(root, metro, external):
    src, api = project(root, metro, external)
    name = ("metro" if metro else "plain") + (" external" if external else " local")
    build(root, name)
    reordered = api.read_text().replace("    fun zebra(): String\n", "").replace(
        "    val banana: Long\n", "    val banana: Long\n    fun zebra(): String\n")
    edits = [("body", src / "Helper.kt", helper(2)),
             ("body again", src / "Helper.kt", helper(3))]
    # The wrapper mentions this class, so Kotlin compiles it again.
    edits.append(("signature", src / "Helper.kt", helper(3, "    fun more(): Int { return 1 }\n")))
    if metro:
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
        write(file, text)
        why, files = build(root, f"{name}, {label}")
        reason = why.get(":lib kotlin")
        assert reason, why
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--keep", type=Path, help="use this new folder and leave it in place")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        base = args.keep or Path(temp)
        for metro in (False, True):
            for external in (False, True):
                root = base / f"{int(metro)}{int(external)}"
                root.mkdir(parents=True)
                try:
                    check(root, metro, external)
                finally:
                    subprocess.run(["tandoor", "stop"], cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


main()
