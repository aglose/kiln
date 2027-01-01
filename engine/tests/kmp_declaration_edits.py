#!/usr/bin/env python3
"""Check edits of declarations and new files in a common Kotlin/JVM library against clean builds."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from kmp import TANDOOR, tandoor, write

ALONE = "KMP declaration edit"
BASE = {
    "Model.kt": '''package sample
import kotlinx.serialization.Serializable

@Serializable data class Item(val id: Int, val name: String = "none", val kind: Kind = Kind.Big)
@Serializable enum class Kind { Big, Small }
sealed interface Shape { data class Box(val side: Int) : Shape; data object Dot : Shape }
@kotlin.jvm.JvmInline value class Id(val text: String)
open class Base { internal open fun size(): Int = 1 }
class Derived : Base() { var items: List<Item> = listOf() }
inline fun <T> twice(block: () -> T): T { block(); return block() }
const val LIMIT = 10
fun interface Check<in T> { fun holds(value: T): Boolean }
abstract class Node<T : Any>(protected val value: T, internal var next: Node<T>? = null) : Iterable<T> {
    lateinit var label: String
    abstract val depth: Int
    open suspend fun load(key: String = "k"): T? = value
    override fun iterator(): Iterator<T> = listOf(value).iterator()
    companion object { const val TOP = "top"; val shared = Id("s"); fun of(n: Int): Node<Int> = Leaf(n) }
}
class Leaf(n: Int) : Node<Int>(n) { override val depth get() = value; operator fun plus(leaf: Leaf) = Leaf(value + leaf.value); inner class In(val a: Int) }
annotation class Limits(val low: Int = 1, val high: Int = 10)
internal fun hidden(id: Id, ids: Map<String, Id> = mapOf()): Id = ids[id.text] ?: id
var changing: Int? = null
suspend fun waits(n: Int): Id? = if (n > 0) Id("$n") else null
object Uses { fun all(): String = visible(1) }
''',
    "Title.kt": 'package sample\n\nfun title(a: Int = 1): String = "" + zone\n',
    "Zone.kt": 'package sample\n\nval zone: String = "Berlin"\n',
    "Calls.kt": 'package sample\n\nfun calls(): String = title()\nfun inferred() = title().length\n',
    "Chain.kt": 'package sample\n\nfun chain(): String = "" + inferred()\n',
    "Shown.kt": 'package sample\n\nfun visible(a: Int): String = "v" + a\nfun Any.show(): String = "any"\nfun free(): Int = 1\n',
    "Shows.kt": 'package sample\n\nfun shows(): String = "text".show()\n',
    "inner/Deep.kt": 'package sample.inner\n\nimport sample.*\n\nfun deep(): Int = free() + LIMIT\n',
    # Every build has to repeat its warning.
    "Warns.kt": 'package sample\n\nfun warns(a: Int): Int = a!!\n',
}
# One line with many things that the compiler takes from the classes of the other files.
RICH = '''package sample
import kotlin.math.max
import kotlinx.serialization.json.Json as Codec

private val cache: MutableMap<String, Item> = mutableMapOf()
internal var count: Int = 0

/** Every kind of reference to a class of the same module. */
fun rich(items: List<Item>, id: Id, shape: Shape, limit: %s): Map<Kind, List<String>> {
    count = max(count, items.size)
    val size = when (shape) { is Shape.Box -> shape.side; Shape.Dot -> 0 }
    val derived = Derived()
    derived.items = items
    for ((key, name, kind) in derived.items) cache["$key"] = Item(key, name.ifEmpty { id.text }, kind)
    return items.filter { it.id > size && it.id < limit + derived.size() }.groupBy { it.kind }
        .mapValues { (kind, all) -> all.map { item -> when (kind) { Kind.Big -> item.name; Kind.Small -> item.copy(id = 1).name } } }
}
fun <T> List<T>.largest(or: T): T where T : Any, T : Comparable<T> = maxOrNull() ?: or
fun wrapped(vararg all: String): List<Id> = all.map { Id(it) } + Id("${all.size} ${Kind.entries.size} ${Shape.Dot}")
suspend fun later(block: suspend (Int) -> Item?): Item { val a = block(1); return a ?: block(2) ?: Item(LIMIT) }
tailrec fun down(n: Int): Int = if (n <= 0) n else down(n - 1)
fun make(): (Int) -> Shape = { n -> if (n > 1) Shape.Box(n) else Shape.Dot }
'''

REFERENCES = '''package sample

fun references(a: %s): List<Any> = listOf(::hidden, ::visible, ::changing, Node<Int>::label, Leaf::depth, Item::name, Id::text, Uses::all, Leaf(1)::plus, Item::class, Id::class)
fun nodes(ids: Map<String, Id>, node: Node<Int>): Map<String, Id> {
    val check = Check<Int> { it > node.depth && Node.TOP.length < it }
    val leaf = Leaf(1) + Leaf(2)
    leaf.label = Node.TOP + LIMIT + Node.shared
    leaf.next = Node.of(3)
    val inner = leaf.In(4)
    if (node is Leaf && check.holds(inner.a)) for (n in node) changing = (changing ?: 0) + n
    return ids + (leaf.label to hidden(Id(Kind.valueOf("Big").name), ids)) + ("x" to hidden(Node.shared))
}
suspend fun waiting(node: Node<Int>, more: Node<String>?): Id? {
    var last: Id? = null
    for (n in 0 until (node.load() ?: 0)) { last = waits(n) ?: waits(node.load("b") ?: 1); more?.load()?.let { last = Id(it) } }
    return last
}
fun smart(a: Any, shape: Shape?): Int = when {
    a is Item && a.kind == Kind.Small -> a.id
    a is Id -> a.text.length
    else -> when (shape) { is Shape.Box -> shape.side; Shape.Dot -> 1; null -> try { a as Int } catch (e: ClassCastException) { LIMIT } finally { changing = null } }
}
fun nothing(why: String): Nothing = throw IllegalStateException(why, null)
internal fun described(kind: Kind): String = when (kind) { Kind.Big -> "b" ; Kind.Small -> nothing("small") }
'''


class Library:
    def __init__(self, root):
        self.root = root
        self.main = root / "core/src/commonMain/kotlin/sample"
        write(root, "tandoor.xdl", 'project {\n  name "declarations"\n  tools { kotlin "2.5.0" }\n  repositories [:mavenCentral]\n}\n')
        write(root, "core/tandoor.xdl", '''kmpLibrary {
  jvm { java 21 }
  kotlin { moduleName "Declarations:core" }
  serialization {}
  commonMain { api ["org.jetbrains.kotlinx:kotlinx-serialization-json:1.12.0"] }
}
''')
        self.seen = {}
        self.show(BASE)

    def show(self, files):
        """Make these the sources, without touching the equal ones."""
        self.files = dict(files)
        for path in self.main.rglob("*.kt") if self.main.exists() else []:
            if path.relative_to(self.main).as_posix() not in files:
                path.unlink()
        for name, text in files.items():
            path = self.main / name
            if not path.exists() or path.read_text() != text:
                write(self.main, name, text)

    def build(self, ok=True):
        return tandoor(self.root, "build", ":core", "--target", "jvm", "--locked", "--offline", ok=ok)

    def result(self, report):
        state, = (self.root / ".tandoor").glob("*/state.json")
        names, = (self.root / ".tandoor").rglob("names")
        snapshot = Path(json.loads(state.read_text())["outs"][":core kotlin"]["snap"])
        classes = {p.relative_to(names.parent).as_posix(): p.read_bytes() for p in (names.parent / "kotlin").rglob("*") if p.is_file()}
        return dict(classes, jar=Path(report["jar"]).read_bytes(), snapshot=snapshot.read_bytes(), names=names.read_bytes(),
                    warnings=report["warnings"])

    def edit(self, alone, /, *removed, **changed):
        """Change files and build. `alone`: the names of the files that were compiled, or None for the whole module."""
        files = {k: v for k, v in self.files.items() if k not in removed}
        self.show(files | {k.replace("__", "/") + ".kt": v for k, v in changed.items()})
        report = self.build()
        why, = [s["why"] for s in report["steps"] if s["step"] == ":core kotlin"]
        if alone is None:
            assert ALONE not in why, why
        else:
            first, more = alone.split()[:3], len(alone.split()) - 3
            assert why == f"{ALONE}, compiled only {', '.join(f'{f}.kt' for f in first)}" + (f" and {more} more" if more > 0 else ""), why
        self.seen[json.dumps(self.files)] = why, self.result(report)
        return why

    def clean(self):
        """Compare every revision with a clean build of it, which has no history either."""
        for revision, (why, expected) in self.seen.items():
            self.show(json.loads(revision))
            state, = (self.root / ".tandoor").glob("*/state.json")
            shutil.rmtree(state.parent)
            report = self.build()
            assert [s["why"] for s in report["steps"]][0].startswith("first time"), report
            actual = self.result(report)
            different = [k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k)]
            assert not different, f"{why}: {different} differ from a clean build"
        self.seen.clear()

    def fails(self, message, **changed):
        """An error is reported as the whole compiler does, and does not stay after it is corrected."""
        before = self.files
        self.show(before | {f"{k}.kt": v for k, v in changed.items()})
        report = self.build(ok=False)
        assert message in str(report).lower(), report
        self.show(before)
        self.build()


def title(parameters, body='"" + zone'):
    return f"package sample\n\nfun title({parameters}): String = {body}\n"


def plain(lib):
    lib.edit("Calls Chain Title", Title=title("a: Long = 1"))
    # A body concerns nobody else.
    lib.edit("Title", Title=title("a: Long = 1", "\"\" + zone + a"))
    lib.edit("Added", Added='package sample\n\nfun added(): String = "added"\n')
    lib.edit("Other", Other='package sample\n\nfun other(): String = added() + title(2)\n')
    # The next file sees the last ones, and no longer the old signature.
    lib.edit("Added Other", Added='package sample\n\nfun added(n: Int = 1): String = "added" + n\n')
    lib.edit("More", inner__More="package sample.inner\n\nfun more(): Int = deep()\n")
    lib.edit("Title Zone", Zone='package sample\n\nval zone: CharSequence = "Oslo"\n')
    lib.edit("Zone", Zone='package sample\n\nval zone: CharSequence = "Rome" + LIMIT\n')
    # The same words, but another type.
    for name in ("one", "two"):
        lib.edit(None, **{f"{name}__Kind": f"package sample.{name}\n\nclass Kind\n"})
    taken = "package sample\n\nimport sample.%s.Kind\n\nfun taken(): Kind = Kind()\n"
    lib.edit("Taken", Taken=taken % "one")
    lib.edit("Takes", Takes='package sample\n\nfun takes(): String = "" + taken()\n')
    lib.edit("Taken Takes", Taken=taken % "two")
    lib.edit("Private", Private="package sample\n\nprivate fun only(): Int = 1\n")
    lib.edit("Private", Private="package sample\n\nfun only(): Int = 1\n")
    lib.edit("Add", Add="package sample\n\nfun add(): Int = listOf(1, 2).map { it + 1 }.size\n")
    lib.clean()


def rich(lib):
    lib.edit("Rich", Rich=RICH % "Int = LIMIT")
    lib.edit("Rich", Rich=RICH % "Long = 9L")
    lib.edit("Rich", Rich=RICH.replace("fun make", "fun made").replace("fun down(n: Int)", "fun down(n: Int, m: Int = 0)") % "Long = 9L")
    lib.edit("References", References=REFERENCES % "Int")
    lib.edit("References", References=REFERENCES % "Long")
    lib.clean()


def whole(lib):
    """What a file alone does not show."""
    # Used in a file with types.
    lib.edit(None, Shown=BASE["Shown.kt"].replace("visible(a: Int)", "visible(a: Int, b: Int = 0)"))
    # Another overload is a better match for an unchanged call. That file is compiled too.
    lib.edit("Better Shown Shows", Better='package sample\n\nfun String.show(): String = "better"\n')
    for text in (
        "class Plain",
        "object Single",
        "typealias Text = String",
        "data class New(val a: Int)",
        "class Extra : Base()",
        "class Third(val side: Int) : Shape",
        "const val ONE = 1",
        "inline fun now(block: () -> Unit) = block()",
        "operator fun Item.plus(n: Int): Item = copy(id = id + n)",
        "val lazily by lazy { 1 }",
        "val Int.half: Int get() = this / 2",
        "@Suppress(\"unused\") fun noted(): Int = 1",
        "fun local(): Any = object : Runs { override fun run() {} }\ninterface Runs { fun run() }",
        # The class has more than the source: an inline function's lines, and a serializer with a constructor for it.
        "fun calls2(): Int = twice { 1 }",
        "fun makes(): List<Any> = listOf(::Item)",
        # The instance has the defaults of the annotation, with the lines of the other file.
        "fun limits(): Any = Limits(2)",
        "fun limits(): List<Any> = listOf(1).map { Limits() }",
        "val limits: Any = Limits(high = 3)",
        "fun text(): String = kotlinx.serialization.json.Json.encodeToString(Item.serializer(), Item(1))",
    ):
        lib.edit(None, Whole=f"package sample\n\n{text}\n")
        lib.edit(None, "Whole.kt")
    # The first file of a package, a JVM name and the end of a file.
    lib.edit(None, other__New="package sample.other\n\nfun fresh(): Int = 1\n")
    lib.edit(None, "Better.kt")
    lib.edit(None, Named='@file:kotlin.jvm.JvmName("Name")\npackage sample\n\nfun named(): Int = 1\n')
    # A component makes a type usable in another place without its name.
    lib.edit(None, Component="package sample\n\noperator fun Item.component9(): Int = 1\n")
    lib.clean()


def root(lib):
    """Inline functions of files without a package."""
    lib.edit(None, Root='''import sample.Kind

inline fun rootWhen(kind: Kind): Int = when (kind) { Kind.Big -> 1; Kind.Small -> 2 }
inline fun rootBlock(block: () -> Int): Int = block() + 1
inline val rootValue: Int get() = 4
object RootObject { inline fun inObject(block: () -> Int): Int = block() }
fun rootPlain(): Int = 1
''')
    for name, call in (("rootWhen", "rootWhen(kind)"), ("rootBlock", "rootBlock { 2 }"), ("rootValue", "rootValue"), ("RootObject", "RootObject.inObject { 1 }")):
        lib.edit(None, Calls2=f"package sample\n\nimport {name}\n\nfun calls2(kind: Kind): Int = {call}\n")
    lib.edit("Calls2", Calls2="package sample\n\nimport rootPlain\n\nfun calls2(kind: Kind): Int = rootPlain()\n")
    lib.clean()


def signs(lib):
    """A name ends where Kotlin ends it, which is before most signs that are not ASCII."""
    for sign in "°€…²»½":
        lib.show(BASE)
        lib.build()
        lib.edit("Sign", Sign=f'package sample\n\nfun sign(): String = "«$zone{sign}"\n')
        lib.edit("Sign Title Zone", Zone='package sample\n\nval zone: CharSequence = "Oslo"\n')
        lib.fails("unresolved reference", Zone="package sample\n\nval zones: String = \"Oslo\"\n", Title=title("a: Int = 1", '""'))
        lib.fails("private", Zone="package sample\n\nprivate val zone: String = \"Oslo\"\n", Title=title("a: Int = 1", '""'))
        # It hides the one of the star import.
        lib.edit("Near", inner__Near=f'package sample.inner\n\nimport sample.*\n\nfun near(): String = "$zone{sign}"\n')
        lib.edit("Sign Title Zone Hides Near", inner__Hides="package sample.inner\n\nval zone: Int = 1\n")
        # A class has the name.
        lib.edit(None, Member=f'package sample\n\nclass Member {{ fun text(): String = "$zone{sign}" }}\n')
        lib.edit(None, Zone='package sample\n\nval zone: String = "Rome"\n')
    # These go on. Long.kt has another name, but it could end before the é, and to compile it too does no harm.
    lib.edit(None, "Member.kt", "Sign.kt", "inner/Near.kt", "inner/Hides.kt")
    lib.edit("Long", Long='package sample\n\nfun long(zoneé: Int, größe: Int): String = "$zoneé $größe"\n')
    lib.edit("Long Title Zone", Zone='package sample\n\nval zone: CharSequence = "Oslo"\n')
    lib.edit("Long Size", Size="package sample\n\nval größe: Int = 1\n")
    lib.edit("Long Size", Size="package sample\n\nval größe: Long = 1\n")
    lib.clean()


def types(lib):
    """What the class file of another source does not tell in the same way."""
    lib.edit("Callback", Callback="package sample\n\nfun callback(): (count: Int, List<Int>) -> Unit = { _, _ -> }\n")
    lib.edit(None, Inferred="package sample\n\nfun infers() = callback()\n")
    lib.edit("Callback Inferred", Callback="package sample\n\nfun callback(): (Int, List<Int>) -> Unit = { _, _ -> }\n")
    lib.edit("Inferred", Inferred="package sample\n\nfun infers() = listOf(callback())\n")
    lib.edit(None, Alias='''package sample

typealias Numbers = List<Int>
typealias Named = Map<String, Numbers>
open class Holder<T>(val held: T)
class Held(named: Named) : Holder<Named>(named)
fun named(): Named = mapOf()
''')
    for text in ("fun infers(named: Named): Int = 1", "fun infers() = named()", "fun infers(): Int = named().size", "fun infers() = Held(named()).held",
                 "fun infers(held: Held) = held.held", "fun infers(): Any = kotlin.reflect.typeOf<Named>()"):
        lib.edit(None, Inferred=f"package sample\n\n{text}\n")
    lib.edit(None, "Alias.kt", "Inferred.kt")
    declared = '''package sample

import kotlin.reflect.KClass

@Target(AnnotationTarget.TYPE) annotation class Of(val type: KClass<*>)
@Target(AnnotationTarget.TYPE) annotation class All(val types: Array<KClass<*>>, val count: Int = 1)
'''
    lib.edit(None, DataModel="package data\n\nclass Model\n", Annotated=declared)
    lib.edit("Inferred", Inferred="package sample\n\nfun infers(): Int = 1\n")
    for type in ("@Of(String::class) String", "List<@Of(Int::class) String>", "@All([String::class, Int::class], 2) String", "Map<Int, @Of(Kind::class) String>",
                 "(@Of(Item::class) String) -> Unit", "@Of(String::class) data.Model"):
        for kind in ("fun annotated()", "val annotated"):
            lib.edit(None, Annotated=declared + f"{kind}: {type} = TODO()\n")
            lib.edit(None, Inferred=f"package sample\n\n{kind.replace('annotated', 'infers')} = annotated{kind[13:]}\n")
            lib.edit(None, Inferred="package sample\n\nfun infers(): Int = 1\n")
    lib.edit(None, "DataModel.kt", "Annotated.kt", "Inferred.kt")
    lib.edit("Title", Title=title("a: Int = 1", "\"\" + zone + 9"))
    lib.clean()


def errors(lib):
    lib.edit("Title", Title=title("a: Int = 1", "\"\" + zone + 1"))
    # Calls.kt does not fit any more.
    lib.fails("no value passed", Title=title("a: Int"))
    lib.fails("unresolved reference", Title=title("a: Int = 1", "\"\" + zone + missing()"))
    # A function that the file itself no longer has is still in its old class.
    lib.edit("Shown", Shown=BASE["Shown.kt"] + "fun gone(): Int = 1\n")
    lib.fails("unresolved reference", Shown=BASE["Shown.kt"].replace("= 1", "= gone()"))
    # The same declaration in two files.
    lib.fails("conflicting", Twice="package sample\n\nfun free(): Int = 2\n")
    lib.fails("no corresponding 'expect' declaration", Real="package sample\n\nactual fun real(): Int = 2\n")
    # A warning is shown, which takes the whole compiler. Without it the file has nothing to say any more.
    lib.edit(None, Other="package sample\n\nfun other(a: Int): Int = a!!\n")
    lib.edit("Title", Title=title("a: Int = 1", "\"\" + zone + 8"))
    assert len(lib.build()["warnings"]) in (0, 2)
    lib.edit("Warns", Warns="package sample\n\nfun warns(a: Int): Int = a\n")
    lib.edit("Other", Other="package sample\n\nfun other(a: Int): Int = a\n")
    lib.clean()


def damaged(lib):
    """Only complete outputs of the last build are a basis."""
    names, = (lib.root / ".tandoor").rglob("names")
    lib.edit("Title", Title=title("a: Int = 1", "\"\" + zone + 2"))
    (names.parent / "kotlin/sample/ShownKt.class").write_bytes(b"partial")
    lib.edit(None, Title=title("a: Int = 1", "\"\" + zone + 3"))
    names.write_bytes(names.read_bytes()[:-8])
    lib.edit(None, Title=title("a: Int = 1", "\"\" + zone + 4"))
    (names.parent / "compiling").touch()
    lib.edit(None, Title=title("a: Int = 1", "\"\" + zone + 5"))
    before = lib.files
    lib.edit("Title", Title=title("a: Int = 1", "\"\" + zone + 6"))
    expected = lib.seen[json.dumps(before)][1]
    lib.show(before)
    report = lib.build()
    assert [s["why"] for s in report["steps"]][0] == "restored previous Kotlin outputs", report
    assert lib.result(report) == expected
    # A source for one platform ends it for the whole module.
    platform = write(lib.root, "core/src/jvmMain/kotlin/Platform.kt", "package sample\n\nfun platform(): Int = 1\n")
    lib.edit(None, Title=title("a: Int = 1", "\"\" + zone + 7"))
    lib.edit(None, Title=title("a: Long = 1", "\"\" + zone + 7"))
    lib.fails("unresolved reference", Title=title("a: Long = 1", "\"\" + zone + platform()"))
    platform.unlink()
    lib.seen.clear()


def cached(lib):
    """A result of the action cache has its warnings too."""
    os.environ["TANDOOR_CACHE"] = "on"
    try:
        lib.edit(None, Warns=f"package sample\n\n// {lib.root}\nfun warns(a: Int): Int = a!!\n")
        state, = (lib.root / ".tandoor").glob("*/state.json")
        shutil.rmtree(state.parent)
        report = lib.build()
        assert report["steps"][0]["why"] == "restored from the action cache", report
        assert report["warnings"], report
        lib.edit("Title", Title=title("a: Int = 1", "\"\" + zone + 1"))
    finally:
        os.environ["TANDOOR_CACHE"] = "off"
    lib.clean()


if __name__ == "__main__":
    import sys
    os.environ["TANDOOR_CACHE"] = "off"
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    for check in (plain, rich, whole, root, signs, types, errors, damaged, cached):
        if sys.argv[1:] and check.__name__ not in sys.argv[1:]:
            continue
        with TemporaryDirectory(prefix="tandoor-kmp-declarations-") as tmp:
            library = Library(Path(tmp).resolve())
            try:
                subprocess.run([TANDOOR, "lock"], cwd=library.root, check=True)
                library.build()
                check(library)
            finally:
                subprocess.run([TANDOOR, "stop"], cwd=library.root, check=True)
        print(f"{check.__name__} passed", flush=True)
