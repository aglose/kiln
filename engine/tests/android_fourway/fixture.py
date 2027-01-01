#!/usr/bin/env python3
"""The Android app that all tools build: 45 modules in four layers, about 400 Kotlin files. See README.md.

    fixture.py ROOT    write the sources, resources, fixture.json and the locked libraries to an empty folder

Everything here is the same for every tool. Build files belong to the adapters.
"""
import hashlib
import json
import os
from pathlib import Path
import sys
import urllib.request

HERE = Path(__file__).resolve().parent
KOTLIN = "2.5.0"
COMPILE_SDK, MIN_SDK, BUILD_TOOLS = 36, 24, "36.0.0"
ANDROID_GRADLE = "9.5.3"  # Gradle's Android plugin, and the version whose D8 Tandoor takes
FILES = 9  # Kotlin files per module

# Direct dependencies. tandoor.lock pins these and everything below them by SHA-256.
LIBRARIES = {
    "coroutines-core": "org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0",
    "coroutines-android": "org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0",
    "core-ktx": "androidx.core:core-ktx:1.18.0",
    "activity-compose": "androidx.activity:activity-compose:1.13.0",
    "compose-runtime": "androidx.compose.runtime:runtime:1.11.4",
    "compose-ui": "androidx.compose.ui:ui:1.11.4",
    "compose-foundation": "androidx.compose.foundation:foundation:1.11.4",
    "compose-material3": "androidx.compose.material3:material3:1.4.0",
    "junit": "junit:junit:4.13.2",
}
JVM = ["coroutines-core"]
ANDROID = ["coroutines-android", "core-ktx"]
COMPOSE = ["compose-runtime", "compose-ui", "compose-foundation", "compose-material3"]
REPOSITORIES = {
    "google": "https://dl.google.com/dl/android/maven2",
    # Google's mirror of Maven Central. The checksums come from the lock.
    "mavenCentral": "https://maven-central.storage-download.googleapis.com/maven2",
}


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def _modules():
    """name -> kind (jvm, android, compose or app), direct module dependencies and direct libraries."""
    found = {}

    def add(name, kind, deps, libraries):
        found[name] = dict(name=name, kind=kind, namespace=f"race.{name}", deps=list(dict.fromkeys(deps)),
                           libraries=libraries, tests=["junit"] if name == "core1" else [])

    for i in range(12):
        add(f"core{i}", *(("jvm", [], JVM) if i < 8 else ("android", [f"core{i - 8}"], ANDROID)))
    for i in range(12):
        if i < 8:
            add(f"data{i}", "android", ["core0", f"core{1 + i % 7}", f"core{8 + i % 4}"], ANDROID)
        else:
            add(f"data{i}", "jvm", ["core0", f"core{i - 7}", f"core{i - 4}"], JVM)
    for i in range(20):
        compose = i < 8
        add(f"feature{i}", "compose" if compose else "android",
            [f"data{i % 12}", f"data{(i + 3) % 12}", "core0", f"core{8 + i % 4}", *(["data0"] if i < 6 else [])],
            ANDROID + (COMPOSE if compose else []))
    add("app", "app", [*(f"feature{i}" for i in range(20)), "data0", "core0"], ANDROID + COMPOSE + ["activity-compose"])
    return found


MODULES = _modules()


def is_android(module):
    return MODULES[module]["kind"] != "jvm"


def closure(module):
    """All modules below this one, without it, nearest first."""
    seen, queue = {}, list(MODULES[module]["deps"])
    while queue:
        name = queue.pop(0)
        if name not in seen:
            seen[name] = None
            queue += MODULES[name]["deps"]
    return list(seen)


def sources(root, module):
    return root / module / "src/main/kotlin/race" / module


# ---- generated sources. The numbers only make the files differ.

def _item(module, n):
    name, seed = f"{module.capitalize()}Item{n}", sum(map(ord, module)) * 31 + n
    other = MODULES[module]["deps"]
    lower = f"race.{other[n % len(other)]}.describe{n % 6}(id)" if other else f'"{module}-{n}-" + id'
    near = f"describe{n - 1}(id + 1)" if n else '"first"'
    label = f"context.getString(R.string.{module}_label_{n})"
    view = f'''
class {name}View(context: Context) : LinearLayout(context) {{
    private val title = TextView(context)

    init {{
        orientation = VERTICAL
        setBackgroundColor(context.getColor(R.color.{module}_color_{n % 4}))
        addView(title)
    }}

    fun show(state: {name}State) {{
        title.text = when (state) {{
            {name}State.Idle -> {label}
            is {name}State.Ready -> state.items.joinToString {{ it.title }}
            is {name}State.Failed -> state.reason
        }}
    }}
}}
''' if is_android(module) else ""
    android = "import android.content.Context\nimport android.widget.LinearLayout\nimport android.widget.TextView\n" if view else ""
    return f'''package race.{module}

{android}import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.map

data class {name}(val id: Int, val title: String, val score: Double, val tags: List<String>) {{
    val visible: Boolean get() = score > {seed % 7}.5 && tags.isNotEmpty()
    fun renamed(next: String): {name} = copy(title = next.trim(), score = score + {seed % 11})
}}

sealed interface {name}State {{
    data object Idle : {name}State
    data class Ready(val items: List<{name}>) : {name}State
    data class Failed(val reason: String) : {name}State
}}

interface {name}Source {{
    val state: Flow<{name}State>
    suspend fun refresh(page: Int): {name}State
}}

internal class {name}Memory(private val size: Int) : {name}Source {{
    private val current = MutableStateFlow<{name}State>({name}State.Idle)
    private val saved = mutableMapOf<Int, List<{name}>>()
    override val state: Flow<{name}State> = current.map {{ value ->
        if (value is {name}State.Ready) value.copy(items = value.items.filter {{ it.visible }}) else value
    }}

    override suspend fun refresh(page: Int): {name}State {{
        val items = saved.getOrPut(page) {{
            (0 until size).map {{ index ->
                val id = page * size + index
                {name}(id, describe{n}(id), (id * {seed % 13 + 1}) / 3.0, listOf("tag-${{id % {seed % 5 + 2}}}"))
            }}
        }}
        val next = if (items.isEmpty()) {name}State.Failed("empty page $page") else {name}State.Ready(items)
        current.value = next
        return next
    }}
}}

fun source{n}(size: Int = {seed % 17 + 3}): {name}Source = {name}Memory(size)

fun describe{n}(id: Int): String = when {{
    id < 0 -> "{module}-{n}-invalid"
    id % {seed % 5 + 2} == 0 -> {lower}
    else -> {near}
}}

fun List<{name}>.best{n}(limit: Int): List<{name}> =
    groupBy {{ it.tags.firstOrNull().orEmpty() }}
        .mapValues {{ (_, group) -> group.sortedByDescending {{ it.score }}.take(limit) }}
        .values.flatten()
{view}'''


def _screen(module, text):
    """The Compose edit point of a Compose feature."""
    title = module.capitalize()
    return f'''package race.{module}

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp

@Composable
fun {title}Screen(modifier: Modifier = Modifier) {{
    var page by remember {{ mutableIntStateOf(0) }}
    val rows = remember(page) {{ List(20) {{ describe1(page * 20 + it) }} }}
    Column(modifier.padding(16.dp)) {{
        {title}Heading()
        Button(onClick = {{ page++ }}) {{ Text(stringResource(R.string.{module}_label_1)) }}
        LazyColumn {{ items(rows) {{ row -> Text(row, Modifier.padding(4.dp)) }} }}
    }}
}}

@Composable
private fun {title}Heading() {{
    Text("{text}", style = MaterialTheme.typography.titleLarge)
}}
'''


def _resources(root, module):
    res = root / module / "src/main/res"
    strings = "".join(f'    <string name="{module}_label_{n}">{module} label {n}</string>\n' for n in range(16))
    write(res / "values/strings.xml", f"<resources>\n{strings}</resources>\n")
    colors = "".join(f'    <color name="{module}_color_{n}">#FF{(sum(map(ord, module)) * 7919 + n * 104729) % 0x1000000:06X}</color>\n'
                     for n in range(4))
    write(res / "values/colors.xml", f"<resources>\n{colors}</resources>\n")
    write(res / f"drawable/{module}_icon.xml", f'''<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="24dp" android:height="24dp" android:viewportWidth="24" android:viewportHeight="24">
    <path android:fillColor="@color/{module}_color_0" android:pathData="M4,4h16v{4 + len(module)}h-16z"/>
</vector>
''')
    write(res / f"layout/{module}_row.xml", f'''<LinearLayout xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="match_parent" android:layout_height="wrap_content" android:background="@color/{module}_color_1">
    <ImageView android:id="@+id/{module}_image" android:layout_width="24dp" android:layout_height="24dp"
        android:contentDescription="@string/{module}_label_0" android:src="@drawable/{module}_icon"/>
</LinearLayout>
''')


def generate(root):
    """Write the sources to root. The same bytes every time."""
    root.mkdir(parents=True, exist_ok=True)
    if any(root.iterdir()):
        raise ValueError(f"{root} is not empty")
    for name, module in MODULES.items():
        # Messages, screens and the activity take the place of some items.
        special = {"app": 3, "core0": 1, "data0": 1, "core1": 1}.get(name, 1 if module["kind"] == "compose" else 0)
        special += name in CALLERS
        for n in range(FILES - special):
            write(sources(root, name) / f"Item{n}.kt", _item(name, n))
        if name in CALLERS:
            low = "core0" if name.startswith("data") else "data0"
            write(sources(root, name) / "Caller.kt",
                  f"package race.{name}\n\nfun called(): String = race.{low}.message()\n")
        if module["kind"] == "jvm":
            continue
        _resources(root, name)
        write(root / name / "src/main/AndroidManifest.xml",
              '<manifest xmlns:android="http://schemas.android.com/apk/res/android"/>\n')
    screens = [m for m in MODULES if MODULES[m]["kind"] == "compose"]
    write(sources(root, "app") / "MainActivity.kt", f'''package race.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text

class MainActivity : ComponentActivity() {{
    override fun onCreate(savedInstanceState: Bundle?) {{
        super.onCreate(savedInstanceState)
        setContent {{
            MaterialTheme {{
                Column {{
                    Text(read())
{"".join(f"                    race.{m}.{m.capitalize()}Screen(){chr(10)}" for m in screens)}                }}
            }}
        }}
    }}
}}
''')
    write(sources(root, "app") / "Reader.kt", "package race.app\n\nfun read(): String = message()\n")
    Edits(root)
    write(root / "fixture.json", json.dumps(dict(
        kotlin=KOTLIN, compileSdk=COMPILE_SDK, minSdk=MIN_SDK, buildTools=BUILD_TOOLS, libraries=LIBRARIES,
        modules=list(MODULES.values())), indent=1) + "\n")


# Modules with a file that calls message() of the layer below, besides the chain app -> data0 -> core0.
CALLERS = (*(f"data{i}" for i in range(1, 4)), *(f"feature{i}" for i in range(1, 6)))


# ---- edits

LEVELS = {"app": "app", "middle": "data0", "low": "core0"}
# The parameter has a default, so callers omit it and must still be compiled again. A new type every round.
TYPES = ("Int", "Long", "Float", "Double", "Short", "Byte", "Boolean", "Char")
# Job, as in the rules and the dashboard. Clean, restart, unchanged, undo and branch are steps of a session in race.py.
EDITS = ("app-string", "middle-string", "low-string", "app-signature", "middle-signature", "low-signature",
         "compose-string", "resource-value", "new-resource", "manifest", "test")
TEST_MODULE, TEST_CLASS = "core1", "race.core1.CheckedTest"


class Edits:
    """Changes the fixture's edit points. Each revision gives new text; paths are in README.md."""

    def __init__(self, root):
        self.root = root
        self.files = {level: sources(root, module) / "Message.kt" for level, module in LEVELS.items()}
        self.screen = sources(root, "feature0") / "Screen.kt"
        self.values = root / "app/src/main/res/values"
        self.manifest = root / "app/src/main/AndroidManifest.xml"
        self.checked = sources(root, TEST_MODULE) / "Checked.kt"
        self.test = root / TEST_MODULE / "src/test/kotlin/race" / TEST_MODULE / "CheckedTest.kt"
        self.body, self.signature = dict.fromkeys(LEVELS, 0), dict.fromkeys(LEVELS, 0)
        for level in LEVELS:
            self._message(level)
        for module in MODULES:
            if MODULES[module]["kind"] == "compose":
                write(sources(root, module) / "Screen.kt", _screen(module, f"{module} heading"))
        for job in ("compose-string", "resource-value", "manifest", "test"):
            self.change(job, 0)

    def _message(self, level):
        below = {"app": " + race.data0.message()", "middle": " + race.core0.message()", "low": ""}[level]
        write(self.files[level], f'''package race.{LEVELS[level]}

private fun part(): String = "{marker(level + "-string", self.body[level])}"

fun message(option: {TYPES[self.signature[level] % len(TYPES)]}? = null): String = part() + option.toString(){below}
''')

    def change(self, job, revision):
        if job.endswith(("-string", "-signature")) and job != "compose-string":
            level, kind = job.split("-")
            (self.body if kind == "string" else self.signature)[level] = revision
            self._message(level)
        elif job == "compose-string":
            write(self.screen, _screen("feature0", marker(job, revision)))
        elif job == "resource-value":
            write(self.values / "race.xml",
                  f'<resources>\n    <string name="race_value" translatable="false">{marker(job, revision)}</string>\n</resources>\n')
        elif job == "new-resource":
            path = self.values / f"race_new_{revision}.xml"
            if path.exists():
                raise ValueError("new resource already present")
            write(path, f'<resources>\n    <string name="{marker(job, revision)}" translatable="false">new</string>\n</resources>\n')
        elif job == "manifest":
            write(self.manifest, f'''<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <application android:label="Race" android:icon="@drawable/app_icon" android:theme="@android:style/Theme.Material.Light.NoActionBar">
        <meta-data android:name="race.revision" android:value="{marker(job, revision)}"/>
        <activity android:name="race.app.MainActivity" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN"/>
                <category android:name="android.intent.category.LAUNCHER"/>
            </intent-filter>
        </activity>
    </application>
</manifest>
''')
        elif job == "test":
            write(self.checked, f'package race.core1\n\nfun checked(): String = "{marker(job, revision)}"\n')
            write(self.test, f'''package race.core1

import org.junit.Assert.assertEquals
import org.junit.Test

class CheckedTest {{
    @Test
    fun revision{revision}() = assertEquals("{marker(job, revision)}", checked())
}}
''')
        else:
            raise ValueError(job)


def marker(job, revision):
    """The text that an edit leaves in the APK, or in core1's classes for the test. Never a prefix of another revision's."""
    return f"race_{job.replace('-', '_')}_{revision}_end"


def descriptor(revision):
    """The JVM type of message()'s parameter."""
    name = {"Int": "Integer", "Char": "Character"}.get(TYPES[revision % len(TYPES)], TYPES[revision % len(TYPES)])
    return f"Ljava/lang/{name};"


# ---- libraries

def read_lock(lock):
    """Libraries of the app and of core1's test from tandoor.lock: id -> file, sha256, url, direct deps."""
    library, sections, current = {}, {}, None
    for line in lock.read_text().splitlines():
        if line.startswith("["):
            current = sections.setdefault(line[1:-1].split(" debug")[0], [])
        elif current is None and line.startswith("library "):
            _, name, file, sha, repository, *published = line.split()
            group, artifact, version = name.split(":")[:3]
            library[name] = dict(id=name, file=file, sha256=sha, url="/".join(
                [REPOSITORIES[repository], group.replace(".", "/"), artifact, version, *(published or [file])]))
        elif current is not None and line:
            current.append(line)
    found = {}
    for section in ("runtime :app", f"runtime :{TEST_MODULE}@test"):
        for name in sections[section]:
            if not name.startswith(":"):
                found.setdefault(name, dict(library[name], deps=[]))
    # Each row holds the position of one library among those of the runtime class path, then those it needs directly.
    runtime = [n for n in sections["runtime :app"] if not n.startswith(":")]
    for row in sections["dependencies :app"]:
        if not row.startswith("base"):
            first, *rest = map(int, row.split())
            found[runtime[first]]["deps"] = [runtime[n] for n in rest]
    hamcrest = [n for n in found if n.startswith("org.hamcrest:")]
    found[LIBRARIES["junit"]]["deps"] = hamcrest  # The test's class path has no graph in the lock.
    return list(found.values())


def library_ids(names, rows):
    """The ids in libraries.json for short names from LIBRARIES."""
    found = []
    for name in names:
        prefix, version = LIBRARIES[name].rsplit(":", 1)
        found += [r["id"] for r in rows if r["id"] in (f"{prefix}{end}:{version}" for end in ("", "-android", "-jvm"))][:1]
    if len(found) != len(names):
        raise ValueError(f"not all in the lock: {names}")
    return found


def stage(root, caches=()):
    """Copy the locked JARs and AARs to ROOT/third_party/libs, and write ROOT/third_party/libraries.json.

    `caches` are folders to look in first. Anything else is downloaded. Every file must have the SHA-256 of the lock.
    """
    target = root / "third_party/libs"
    target.mkdir(parents=True)
    rows = []
    for item in read_lock(HERE / "tandoor.lock"):
        group, artifact, version = item["id"].split(":")
        file = f"{group}.{artifact}-{version}{Path(item['file']).suffix}"
        places = [p for cache in caches for p in (
            cache / "files" / item["sha256"] / item["file"],
            *cache.glob(f"caches/modules-2/files-2.1/{group}/{artifact}/{version}/*/{Path(item['url']).name}"))]
        data = next((d for d in (p.read_bytes() for p in places if p.is_file()) if hashlib.sha256(d).hexdigest() == item["sha256"]), None)
        if data is None:
            with urllib.request.urlopen(item["url"], timeout=120) as response:
                data = response.read()
        if hashlib.sha256(data).hexdigest() != item["sha256"]:
            raise ValueError(f"wrong checksum for {item['id']}")
        (target / file).write_bytes(data)
        rows.append(dict(item, file=f"third_party/libs/{file}"))
    write(root / "third_party/libraries.json", json.dumps(rows, indent=1) + "\n")
    return rows


def main():
    root = Path(sys.argv[1]).resolve()
    generate(root)
    stage(root, [Path(os.getenv("TANDOOR_STORE") or Path.home() / ".cache/tandoor"),
                 Path(os.getenv("GRADLE_USER_HOME") or Path.home() / ".gradle")])


if __name__ == "__main__":
    main()
