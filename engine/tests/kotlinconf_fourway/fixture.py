"""The two JVM projects of the four-way race, described once for all four build systems.

`core` is KotlinConf's :core library (four real files and one small function) with a module that uses it.
`modules` is generated: 30 modules in four layers with 360 Kotlin files. The same arguments give the same bytes.
"""
from dataclasses import dataclass
from pathlib import Path

KOTLIN = "2.5.0"
COROUTINES = "org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0"
SERIALIZATION = "org.jetbrains.kotlinx:kotlinx-serialization-json:1.12.0"
DATETIME = "org.jetbrains.kotlinx:kotlinx-datetime:0.8.0"
JUNIT = "junit:junit:4.13.2"
CLEAN = ("clean-cold", "clean-warm")
COLD = ("restart", "cold-edit")
WARM = ("unchanged", "body", "undo", "body-low", "signature", "signature-low", "new-file", "branch", "test")
JOBS = CLEAN + COLD + WARM
LAYERS = (("core", 6), ("data", 8), ("feature", 12), ("service", 3), ("app", 1))
FILES = 12


@dataclass(frozen=True)
class Module:
    name: str
    sources: str = ""
    deps: tuple = ()
    libraries: tuple = ()
    serialization: bool = False
    tests: bool = False
    common: bool = False  # KotlinConf's :core keeps its files in commonMain

    @property
    def main(self):
        return self.sources or f"{self.name}/src/main/kotlin"

    @property
    def module_name(self):
        # Gradle's name for a multiplatform module, and for the others the one that Buck2's rules always give.
        return "KotlinConfApp:core" if self.common else f"{self.name}.{self.name}"


@dataclass
class Project:
    name: str
    modules: list
    top: str                  # the module of body, signature, new-file and test
    low: str                  # the module of body-low and signature-low
    targets: dict             # job -> module to build, with the default under ""
    metadata_only: frozenset = frozenset()  # classes whose Kotlin metadata alone may differ, see _core

    def __getitem__(self, name):
        return next(m for m in self.modules if m.name == name)

    def target(self, job):
        return self.targets.get(job, self.targets[""])

    def closure(self, name):
        seen = []

        def visit(n):
            for dep in self[n].deps:
                visit(dep)
            if n not in seen:
                seen.append(n)
        visit(name)
        return seen

    @property
    def jobs(self):
        # One library has no lower module. Its body edit is already the one that its user sees.
        return tuple(j for j in JOBS if self.top != self.low or j != "body-low")


def signature(n):
    """A parameter list with other JVM types for each n below 64. Every call leaves the defaults out."""
    return ", ".join(f"p{i}: {'Long' if n >> i & 1 else 'Int'} = {i}" for i in range(6))


def descriptor(n):
    return "".join("J" if n >> i & 1 else "I" for i in range(6))


# ---- the generated project ----

def _layers():
    result, below = [], []
    for layer, count in LAYERS:
        names = [f"{layer}{i}" for i in range(count)]
        for i, name in enumerate(names):
            if layer == "app":
                deps = names_of(below, "service") + names_of(below, "feature")[:3]
            elif not below:
                deps = []
            else:
                last = [n for n in below if n.startswith(PREVIOUS[layer])]
                # The features are dealt out to the services, so the application needs every module.
                start, count = (i * 4, 4) if layer == "service" else (i, 3)
                deps = [last[(start + k) % len(last)] for k in range(count)]
                # Every module uses core0, as in a project with one module of base types.
                deps += [] if "core0" in deps else ["core0"]
            result.append((layer, name, tuple(dict.fromkeys(deps))))
        below += names
    return result


PREVIOUS = {"data": "core", "feature": "data", "service": "feature", "app": "service"}


def names_of(names, prefix):
    return [n for n in names if n.startswith(prefix)]


def _edit(name, body="0", sign=0):
    return f'''package bench.{name}

private fun text(): String = "{name}_body_{body}"

fun {name}Title({signature(sign)}): String = text() + (p0 + p1 + p2 + p3 + p4 + p5)
'''


def _uses(module):
    own = module.name
    lines = "\n".join(f"    bench.{d}.{d}Title()," for d in (own, *module.deps))
    return f'''package bench.{own}

/** Calls the functions whose signature the race changes, in this module and in the ones below. */
fun {own}Titles(): List<String> = listOf(
{lines}
)
'''


def _model(module, k):
    own = module.name
    tag = own.capitalize() + str(k)
    annotation = "@kotlinx.serialization.Serializable\n" if module.serialization else ""
    return f'''package bench.{own}

{annotation}data class Item{tag}(val id: Int, val name: String, val score: Double = {k}.5, val labels: List<String> = emptyList()) {{
    val title: String get() = "$name #$id"
    fun scaled(factor: Double): Item{tag} = copy(score = score * factor)
}}

sealed interface Change{tag} {{
    data class Added(val item: Item{tag}) : Change{tag}
    data class Removed(val id: Int) : Change{tag}
    data object Cleared : Change{tag}
}}

enum class Order{tag} {{ ID, NAME, SCORE }}

class Store{tag}(items: List<Item{tag}> = emptyList()) {{
    private val byId = items.associateByTo(linkedMapOf()) {{ it.id }}

    val size: Int get() = byId.size

    fun apply(change: Change{tag}): Boolean = when (change) {{
        is Change{tag}.Added -> byId.put(change.item.id, change.item) == null
        is Change{tag}.Removed -> byId.remove(change.id) != null
        Change{tag}.Cleared -> byId.isNotEmpty().also {{ byId.clear() }}
    }}

    fun sorted(order: Order{tag}): List<Item{tag}> = when (order) {{
        Order{tag}.ID -> byId.values.sortedBy {{ it.id }}
        Order{tag}.NAME -> byId.values.sortedWith(compareBy({{ it.name }}, {{ it.id }}))
        Order{tag}.SCORE -> byId.values.sortedByDescending {{ it.score }}
    }}

    fun labels(): Map<String, Int> = byId.values.flatMap {{ it.labels }}.groupingBy {{ it }}.eachCount()
}}

inline fun <R : Any> Store{tag}.mapAll(order: Order{tag} = Order{tag}.ID, transform: (Item{tag}) -> R?): List<R> =
    sorted(order).mapNotNull(transform)
'''


def _service(module, k):
    own = module.name
    tag = own.capitalize() + str(k)
    model = own.capitalize() + str(k - 5)
    dep = module.deps[k % len(module.deps)] if module.deps else own
    other = dep.capitalize() + "0"
    return f'''package bench.{own}

import bench.{dep}.Item{other}
import bench.{dep}.Store{other}
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.map

interface Source{tag} {{
    suspend fun load(limit: Int): List<Item{model}>
    fun watch(): Flow<Item{model}>
}}

class Default{tag}(private val step: Int = {k}) : Source{tag} {{
    private val inner = Store{other}(listOf(Item{other}(step, "{dep}")))

    override suspend fun load(limit: Int): List<Item{model}> {{
        delay(0)
        return (0 until limit).map {{ Item{model}(it * step, "{own}-$it", it / 2.0, listOf("l${{it % 3}}")) }}
    }}

    override fun watch(): Flow<Item{model}> = flow {{
        for (i in 0 until step) {{
            emit(i)
            delay(1)
        }}
    }}.map {{ Item{model}(it, inner.sorted(bench.{dep}.Order{other}.ID).joinToString {{ item -> item.title }}) }}
}}

fun total{tag}(items: Iterable<Item{model}>): Double = items.fold(0.0) {{ sum, item -> sum + item.score }}
'''


def _prime(root):
    """A module that nothing uses. Building it in a fresh checkout starts the server and makes the tool's own parts."""
    module = Module("prime", libraries=(COROUTINES, SERIALIZATION), serialization=True, tests=False)
    for k in range(2):
        _write(root / module.main / f"Model{k}.kt", _model(module, k))
    return module


def _test(package, call, expected, revision):
    return f'''package {package}

import org.junit.Assert.assertEquals
import org.junit.Test

class RevisionTest {{
    @Test fun revision{revision}() = assertEquals("{expected}", {call})
}}
'''


def _modules(root):
    modules = []
    for layer, name, deps in _layers():
        module = Module(name, deps=deps, libraries=(COROUTINES, *([SERIALIZATION] if layer in ("core", "data") else [])),
                        serialization=layer in ("core", "data"), tests=layer == "app")
        modules.append(module)
        files = {"Edit.kt": _edit(name), "Uses.kt": _uses(module)}
        files |= {f"Model{k}.kt": _model(module, k) for k in range(5)}
        files |= {f"Service{k}.kt": _service(module, k) for k in range(5, 10)}
        assert len(files) == FILES
        for file, text in files.items():
            _write(root / module.main / "bench" / name / file, text)
    return modules


class ModulesEdits:
    """Each method changes the sources for one job and returns what the compiled classes must contain."""
    top, low = "app0", "core0"

    def __init__(self, root):
        self.root = root
        self.state = {self.top: ["0", 0], self.low: ["0", 0]}

    def file(self, name, file="Edit.kt"):
        return self.root / name / "src/main/kotlin/bench" / name / file

    def _set(self, name, body=None, sign=None):
        state = self.state[name]
        state[0] = state[0] if body is None else str(body)
        state[1] = state[1] if sign is None else sign
        _write(self.file(name), _edit(name, *state))

    def _body(self, name):
        return [(name, f"bench/{name}/EditKt.class", f"{name}_body_{self.state[name][0]}".encode())]

    def _signature(self, name, users):
        types = descriptor(self.state[name][1]).encode()
        return [(m, f"bench/{m}/UsesKt.class", b"(" + types + b"ILjava/lang/Object;)") for m in users]

    @property
    def value(self):
        """What body() needs to return to the current text."""
        return self.state[self.top][0]

    def body(self, n):
        self._set(self.top, body=n)
        return self._body(self.top)

    def body_low(self, n):
        self._set(self.low, body=n)
        return self._body(self.low)

    def signature(self, n):
        self._set(self.top, sign=n)
        return self._signature(self.top, [self.top])

    def signature_low(self, n):
        self._set(self.low, sign=n)
        return self._signature(self.low, [self.low] + [name for _, name, deps in _layers() if self.low in deps])

    def new_file(self, n):
        _write(self.file(self.top, f"Added{n}.kt"), f'package bench.{self.top}\n\nfun added{n}(): String = "added_{n}"\n')
        return [(self.top, f"bench/{self.top}/Added{n}Kt.class", f"added_{n}".encode())]

    def branch(self, n):
        """Another branch: bodies at three levels, a signature and one more file. Returns the way back."""
        files = [self.file(m) for m in ("core1", "data2", "feature1", self.top)]
        before = {f: f.read_bytes() for f in files}
        for name, file in zip(("core1", "data2", "feature1"), files):
            _write(file, _edit(name, f"branch_{n}"))
        state = list(self.state[self.top])
        self._set(self.top, body=f"branch_{n}", sign=state[1] ^ 1)
        extra = self.file(self.top, f"Branch{n}.kt")
        _write(extra, f"package bench.{self.top}\n\nclass Branch{n}\n")
        expected = [(m, f"bench/{m}/EditKt.class", f"{m}_body_branch_{n}".encode()) for m in ("core1", "data2", "feature1", self.top)]

        def back():
            for file, data in before.items():
                file.write_bytes(data)
            extra.unlink()
            self.state[self.top] = state
            return [(m, f"bench/{m}/EditKt.class", f"{m}_body_0".encode()) for m in ("core1", "data2", "feature1")] + self._body(self.top)
        return expected, back

    def test(self, n):
        expected = self.body(n)
        _write(self.root / self.top / "src/test/kotlin/bench" / self.top / "RevisionTest.kt",
               _test(f"bench.{self.top}", f"{self.top}Titles().first()", f"{self.top}_body_{n}15", n))
        return expected

    test_class = "bench.app0.RevisionTest"


# ---- KotlinConf's :core ----

def _core(root, source):
    package = "org/jetbrains/kotlinconf"
    main = "core/src/commonMain/kotlin"
    files = sorted((source / main).rglob("*.kt"))
    if len(files) != 4:
        raise ValueError("expected the four KotlinConf core sources")
    for file in files:
        _write(root / main / file.relative_to(source / main), file.read_text())
    user = "consumer/src/main/kotlin/consumer"
    _write(root / user / "Uses.kt", '''package consumer

import org.jetbrains.kotlinconf.eventZoneTitle

fun zoneTitle(): String = eventZoneTitle()
''')
    return [
        Module("core", sources=main, libraries=(DATETIME, SERIALIZATION), serialization=True, common=True),
        Module("consumer", deps=("core",), tests=True),
    ]


class CoreEdits:
    package = "org/jetbrains/kotlinconf"
    test_class = "consumer.RevisionTest"
    # Any valid zone without "Berlin". Each job of a round takes the next one.
    original = "Europe/Berlin"

    def __init__(self, root):
        self.root = root
        self.zone_file = root / "core/src/commonMain/kotlin" / self.package / "EventTimeZone.kt"
        self.source = self.zone_file.read_text()
        if self.source.count(self.original) != 1:
            raise ValueError("unexpected pinned EventTimeZone.kt")
        self.zone = self.original
        self.value = 0
        self.sign = 0
        self._title()

    def file(self, name):
        return self.zone_file.parent / name

    def _title(self, sign=0):
        self.sign = sign
        _write(self.file("EventZoneTitle.kt"), f'''package org.jetbrains.kotlinconf

fun eventZoneTitle({signature(sign)}): String = EVENT_TIME_ZONE.id + (p0 + p1 + p2 + p3 + p4 + p5)
''')

    def _zone(self, zone):
        self.zone = zone
        _write(self.zone_file, self.source.replace(self.original, zone))
        return [("core", f"{self.package}/EventTimeZoneKt.class", zone.encode())]

    def body(self, n):
        # n = 0 is the original. Fixed offsets give as many different valid zones as needed.
        self.value = n
        return self._zone(zone_name(n) if n else self.original)

    def signature(self, n):
        self._title(n)
        return [("core", f"{self.package}/EventZoneTitleKt.class", b"(" + descriptor(n).encode() + b")Ljava/lang/String;")]

    def signature_low(self, n):
        return self.signature(n) + [("consumer", "consumer/UsesKt.class", b"(" + descriptor(n).encode() + b"ILjava/lang/Object;)")]

    def new_file(self, n):
        _write(self.file(f"Added{n}.kt"), f'package org.jetbrains.kotlinconf\n\nfun added{n}(): String = "added_{n}"\n')
        return [("core", f"{self.package}/Added{n}Kt.class", f"added_{n}".encode())]

    def branch(self, n):
        zone, sign = self.zone, self.sign
        expected = self._zone(zone_name(n))
        self._title(sign ^ 1)
        extra = self.file(f"Branch{n}.kt")
        _write(extra, f"package org.jetbrains.kotlinconf\n\nclass Branch{n}\n")

        def back():
            extra.unlink()
            self._title(sign)
            return self._zone(zone)
        return expected, back

    def test(self, n):
        expected = self.body(n)
        _write(self.root / "consumer/src/test/kotlin/consumer/RevisionTest.kt",
               _test("consumer", "zoneTitle()", f"{self.zone}15", n))
        return expected


def zone_name(n):
    return f"UTC+{n // 60 % 18:02}:{n % 60:02}"


def _write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def generate(kind, root, source=None):
    """Write the sources under root. Returns the project and its edits. No build files."""
    if kind == "modules":
        modules = _modules(root)
        edits = ModulesEdits(root)
        project = Project(kind, [*modules, _prime(root)], "app0", "core0", {"": "app0", "prime": "prime"})
    else:
        modules = _core(root, source)
        edits = CoreEdits(root)
        # Single-library jobs build the library, as the first version of this race did.
        project = Project(kind, [*modules, _prime(root)], "core", "core",
                          {"": "core", "prime": "prime", "signature-low": "consumer", "test": "consumer", "clean-cold": "consumer",
                           "clean-warm": "consumer"},
                          # Gradle and Tandoor compile commonMain as multiplatform code, which the rules of Bazel and
                          # Buck2 cannot say. For value classes Kotlin then writes other metadata, with the same code.
                          frozenset(f"org/jetbrains/kotlinconf/{x}Id.class" for x in
                                    ("AwardCategory", "Nominee", "Partner", "Session", "Speaker")))
    edits.test(0)
    return project, edits
