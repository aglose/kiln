"""Check Kotlin body edits with Metro, with and without Compose."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from metro_edits import write


def run(root, compose, kotlin, metro, check, files):
    write(root / "tandoor.xdl", """project {
  name "bodies"
  defaultVariant "debug"
  tools { kotlin "KOTLIN", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 28 }]
}
""".replace("KOTLIN", kotlin))
    # Match the pinned DuckDuckGo app, including a Javax constructor.
    javax = compose and kotlin == "2.4.21"
    options = ', options ["interop-include-javax-annotations": "true"]' if javax else ""
    plugin = """
  compose { addLibraries false }
  dependencies { implementation ["androidx.compose.runtime:runtime:1.11.4"] }
""" if compose else ""
    if javax:
        plugin = plugin.replace('implementation [', 'implementation ["javax.inject:javax.inject:1", ')
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "demo.app"
  applicationId "demo.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildTypes [debug: { unsigned true }]
  metro { version "METRO"OPTIONS }
""".replace("METRO", metro).replace("OPTIONS", options) + plugin + "}\n")
    main = root / "app/src/main"
    write(main / "AndroidManifest.xml", "<manifest><application/></manifest>")
    src = main / "kotlin"
    # Every file uses trim initially. The first replacement must retire
    # only Screen.kt's trim reads, even though the old hashes were universal.
    service = "class Service @javax.inject.Inject constructor()" if javax else "@Inject class Service"
    write(src / "Graph.kt", """package demo.app
import dev.zacsweers.metro.DependencyGraph
import dev.zacsweers.metro.Inject
fun graphText(s: String): String = s.trim()
SERVICE
@DependencyGraph interface AppGraph { val service: Service }
""".replace("SERVICE", service))
    for n in range(files):
        write(src / f"Service{n}.kt", f"""package demo.app
import dev.zacsweers.metro.Inject
@Inject class Service{n}(val service: Service)
""")
    for package in ("one", "two"):
        write(src / f"{package}.kt", f"""package demo.{package}
fun decorate(s: String): String = "{package} " + s
fun highlight(s: String): String = s + " {package}"
""")
    write(src / "Extras.kt", "package demo.extra\nfun extra() = 1\n")
    ui = "import androidx.compose.runtime.Composable\n@Composable " if compose else ""
    write(src / "Other.kt", "package demo.app\n" + ui + """fun Label(text: String) { println(text) }
fun otherText(s: String): String = s.trim()
class Person(val first: String, val last: String)
""" + ("@Composable " if compose else "") + "fun Heading(text: String) { println(text) }\n")
    remember = 'androidx.compose.runtime.remember { "Hi" }' if compose else 'run { "Hi" }'
    base = "package demo.app\nimport demo.one.decorate\n" + ui + """fun Screen(name: String) {
    Label("Hello")
    val greeting = REMEMBER
    Label("$greeting there $name")
}
fun display(p: Person): String = p.first
public fun count(x: Int): Int = x * 2 + 1
fun title(x: String): String {
    val prefix = "Hi "
    return decorate(prefix + x.trim())
}
""".replace("REMEMBER", remember)
    out = root / ".tandoor/debug"
    graph = out / "app/kotlin/demo/app/AppGraph$Impl.class"

    neutral = "incremental Kotlin for Metro body edit"
    reference = "incremental Kotlin for Metro reference change"
    retry = "full compilation after Metro lookup check"
    full = "full compilation for module-wide Metro lookups"
    outside = "incremental Kotlin for an edit outside Metro"

    def build(label, text, expect=None):
        if isinstance(text, tuple):
            text, other = text
            write(src / "Other.kt", other)
        write(src / "Screen.kt", text)
        names = out / "app/names"
        lookup_time = names.stat().st_mtime_ns if names.exists() else None
        before = graph.stat().st_mtime_ns if graph.exists() else None
        flags = ["--locked", "--offline"] if label != "initial" else []
        proc = subprocess.run(["tandoor", "build", "--json", *flags], cwd=root,
                              stdout=subprocess.PIPE, text=True)
        if proc.returncode:
            raise RuntimeError(proc.stdout[:4000])
        report = json.loads(proc.stdout)
        step = next(s for s in report["steps"] if s["step"] == ":app kotlin")
        print(label, step["seconds"], step["why"], flush=True)
        # R8 may warn per processed class. Compare Kotlin source diagnostics.
        warnings = [w for w in report["warnings"] if (w.get("file") or "").endswith(".kt")]
        if check and expect is not None:
            assert expect in step["why"], step
            if label in ("scope change", "member warning"):
                assert len(warnings) == 1 and warnings[0]["file"].endswith("Screen.kt"), report["warnings"]
            if expect == neutral or label in ("alias", "rename alias"):
                assert names.stat().st_mtime_ns == lookup_time, label
            if expect in (neutral, reference):
                assert before == graph.stat().st_mtime_ns, label
        assert report["ok"] and not report["signed"]
        files = [p for part in ("kotlin", "compose")
                 for p in (out / "app" / part).rglob("*") if p.is_file()]
        files.extend([out / "app/names", Path(report["apk"])])
        return {p: hashlib.sha256(p.read_bytes()).digest() for p in files} | {"warnings": warnings}

    print(kotlin, "Metro + Compose" if compose else "Metro")
    build("initial", base)
    call = base.replace("Hello", "Welcome")
    nested = call.replace('"Hi"', '"Hey"')
    template = nested.replace("there", "again")
    math = template.replace("2 + 1", "3 + 4")
    regroup = math.replace("x * 3 + 4", "(x + 3) * 4")
    block = regroup.replace("Hi ", "Dear ")
    upper = block.replace("trim()", "uppercase()")
    lower = upper.replace("uppercase()", "lowercase()")
    heading = lower.replace("Label(", "Heading(")
    prop = heading.replace("p.first", "p.last")
    both = prop.replace("Heading(", "Label(", 1)
    moved = both.replace("lowercase()", "toString()")
    multiple = moved.replace("toString()", "trim()").replace("p.last", "p.first")
    pair = multiple.replace("trim()", "uppercase()").replace("p.first", "p.last")
    switch = pair.replace("one.decorate", "two.decorate")
    renamed = switch.replace("two.decorate", "one.highlight").replace("decorate(", "highlight(")
    combined = renamed.replace("one.highlight", "two.decorate").replace("highlight(", "decorate(").replace("p.last", "p.first").replace("uppercase()", "lowercase()")
    alias = combined.replace("two.decorate", "two.decorate as style").replace("decorate(", "style(")
    re_alias = alias.replace("style", "formatText")
    redirect = re_alias.replace("two.decorate", "one.highlight")
    star = redirect.replace("one.highlight as formatText", "one.*").replace("formatText(", "highlight(")
    shift = star.replace("one.*", "two.*")
    explicit = shift.replace("two.*", "two.highlight")
    stars = shift.replace("two.*", "two.*\nimport demo.extra.*")
    changed_stars = stars.replace("two.*", "one.*").replace("highlight(", "decorate(")
    edits = [("call", call, neutral), ("lambda", nested, neutral),
             ("template", template, neutral), ("arithmetic", math, neutral),
             ("regroup", regroup, neutral), ("block", block, neutral),
             ("first rename", upper, reference), ("second rename", lower, reference),
             ("UI rename", heading, reference), ("property rename", prop, reference),
             ("both referenced", both, reference), ("scope change", moved, reference),
             ("reset methods", multiple, reference), ("multiple names", pair, reference),
             ("import switch", switch, reference), ("import rename", renamed, reference),
             ("combined", combined, reference),
             ("alias", alias, reference), ("rename alias", re_alias, reference),
             ("redirect alias", redirect, reference), ("wildcard", star, reference),
             ("switch wildcard", shift, reference), ("second wildcard", stars, reference),
             ("wildcard and rename", changed_stars, reference), ("explicit", explicit, reference),
             ("signature", explicit.replace("count(x: Int)", "count(x: Int = 1)"), outside)]
    results = [(label, text, build(label, text, accept)) for label, text, accept in edits]
    for label, text, outputs in results:
        shutil.rmtree(out)
        clean = build("clean " + label, text)
        assert outputs == clean, (label, [p for p in outputs.keys() | clean.keys() if outputs.get(p) != clean.get(p)])

    if check:
        original = (src / "Other.kt").read_text()
        updated = original.replace("s.trim()", "s.uppercase()")
        build("two file baseline", (base, original))
        batch = (base.replace("one.decorate", "two.decorate").replace("p.first", "p.last"), updated)
        outputs = build("two files", batch, reference)
        shutil.rmtree(out)
        assert outputs == build("clean two files", batch)
        # An explicit import can also give way to a same-package call.
        local = batch[0].replace("import demo.two.decorate\n", "").replace("decorate(", "otherText(")
        removed = build("removed import", local, reference)
        added = local.replace("otherText(", "highlight(").replace(
            "package demo.app\n", "package demo.app\nimport demo.one.highlight\n")
        restored = build("added import", added, reference)
        shutil.rmtree(out)
        assert removed == build("clean removed", local)
        shutil.rmtree(out)
        assert restored == build("clean added", added)
        write(src / "Other.kt", original)

        warning = build("warning baseline", moved)
        build("clear warning", both, reference)
        assert warning == build("undo warning", moved, "restored previous Kotlin outputs")

        # Calls inside a class also probe the enclosing class and its
        # superclass. A separate receiver already uses the new spelling.
        member = """package demo.app
import demo.one.decorate
""" + ui + """fun Header() { println("member") }
open class Parent
class Child : Parent() {
    fun other(x: Int): String = x.toString()
    fun render(x: String): String = decorate(x.lowercase())
}
"""
        build("member baseline", member)
        aliased = member.replace("one.decorate", "one.decorate as style").replace("decorate(", "style(")
        renamed = aliased.replace("style", "pretty")
        unaliased = renamed.replace(" as pretty", "").replace("pretty(", "decorate(").replace('"member"', '"title"')
        warned = unaliased.replace("lowercase()", "toString()")
        cases = [("member alias", aliased), ("member rename", renamed),
                 ("member unalias", unaliased), ("member warning", warned)]
        results = [(label, text, build(label, text, reference)) for label, text in cases]
        for label, text, outputs in results:
            shutil.rmtree(out)
            assert outputs == build("clean " + label, text), label

        # Explicit and star imports both probe the implicit receiver.
        write(src / "Extensions.kt", "package demo.extra\nfun String.decorateText() = trim()\n")
        extension = """package demo.app
import demo.extra.decorateText
""" + ui + """fun Header() { println("extension") }
fun String.render() { run { decorateText() } }
"""
        build("extension baseline", extension)
        wildcard = extension.replace("extra.decorateText", "extra.*")
        outputs = build("extension wildcard", wildcard, reference)
        shutil.rmtree(out)
        assert outputs == build("clean extension wildcard", wildcard)

        # A change of star import can alter a public signature with no
        # textual change at the declaration. Reject the entire attempt.
        for package in ("one", "two"):
            write(src / f"Token{package}.kt", f"package demo.{package}\nclass Token\n")
        typed = star + "fun keep(x: Token): Token = x\n"
        build("wildcard type baseline", typed)
        changed = typed.replace("one.*", "two.*")
        outputs = build("wildcard type change", changed, retry)
        shutil.rmtree(out)
        assert outputs == build("clean wildcard type change", changed)

    if check and compose and kotlin == "2.4.21":
        config = root / "app/tandoor.xdl"
        write(config, config.read_text().replace("addLibraries false", "addLibraries false, reports true"))
        build("initial", base)
        outputs = build("reports", call, full)
        assert any((out / "app/compose").rglob("*.txt"))
        shutil.rmtree(out)
        assert outputs == build("clean reports", call)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", type=int, default=0)
    parser.add_argument("--check-steps", action="store_true")
    args = parser.parse_args()
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("CI", None)
    for enabled, kotlin, metro in [(True, "2.4.21", "1.6.0"), (True, "2.5.0", "1.6.1"),
                                   (False, "2.4.21", "1.6.0")]:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            os.environ["TANDOOR_OUT"] = str(root / ".tandoor")
            try:
                run(root, enabled, kotlin, metro, args.check_steps, args.files)
            finally:
                subprocess.run(["tandoor", "stop"], cwd=root, check=True)
