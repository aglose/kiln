"""Check that lint skips what has not changed, and that this never changes a report.

After every change the reports must be those of a clean run in the same folder, byte for byte. Without arguments all
groups run, a few side by side, otherwise only the named ones. Needs tandoor in PATH, a JDK, the Android SDK and version
24.0 of its command line tools, whose checks Tandoor knows.
"""
from concurrent.futures import ThreadPoolExecutor
from difflib import unified_diff
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import xml.etree.ElementTree as ET
from zipfile import ZipFile

ENV = {**os.environ, "TANDOOR_THREADS": "2"}
SDK = Path(os.environ["ANDROID_HOME"])
TOOLS = SDK / "cmdline-tools" / os.environ.get("TANDOOR_CMDLINE_TOOLS", "latest")
COMMAND = ["tandoor", "lint", "--offline", "--json", "--once"]
ALL = {":app", ":core", ":leaf", ":other", ":deep"}


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def layout(text):
    return f"""<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="{text}" />
"""


def wrapper(version):
    return f"distributionUrl=https\\://services.gradle.org/distributions/gradle-{version}-bin.zip\n"


def rule(root, message, body=""):
    """A module with one check. It carries the check compiled, as it has no lint API to compile against."""
    source = root.parent / "Rule.java"
    write(source, f"""package sample;
import com.android.tools.lint.client.api.IssueRegistry;
import com.android.tools.lint.detector.api.*;
import java.util.List;
public class Rule extends IssueRegistry {{
    static final Issue ISSUE = Issue.create("ProbeLayout", "Probe", "Probe", Category.CORRECTNESS, 5, Severity.WARNING,
        new Implementation(Probe.class, Scope.RESOURCE_FILE_SCOPE));
    @Override public List<Issue> getIssues() {{ return List.of(ISSUE); }}
    @Override public int getApi() {{ return ApiKt.CURRENT_API; }}
    public static class Probe extends ResourceXmlDetector {{
        @Override public void visitDocument(XmlContext context, org.w3c.dom.Document document) {{
            {body}
            context.report(ISSUE, document, context.getLocation(document), "{message}");
        }}
    }}
}}
""")
    subprocess.run(["javac", "-nowarn", "-proc:none", "--release", "17", "-d", root / "rules/src/main/resources",
                    "-cp", TOOLS / "lib/lint-classpath.jar", source], check=True)


def fixture(root):
    """The baseline of the app gives every module a report of its own. :leaf uses :core without passing it on to the app.
    Lint takes the project for the folder of :deep, as it finds none with that name, and then reads Gradle's files there."""
    write(root / "tandoor.xdl", """project {
  name "keep"
  defaultVariant "debug"
  modules ["deep": "features/deep"]
  tools { kotlin "2.3.0", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "keep.app"
  applicationId "keep.app"
  targetSdk 36
  versionCode 1
  versionName "1"
  lint { checkDependencies true, xmlReport true, sarifReport true, baseline "baseline.xml" }
  dependencies { implementation [:projects.leaf, :projects.other, :projects.deep] }
}
""")
    write(root / "app/baseline.xml", '<issues format="6" by="lint 24.0">\n</issues>\n')
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root / "app/src/main/res/layout/title.xml", layout("App"))
    write(root / "gradle.properties", "org.gradle.caching=true\n")
    write(root / "gradle/wrapper/gradle-wrapper.properties", wrapper("9.0"))
    write(root / "gradle/libs.versions.toml", '[versions]\nsample = "1"\n')
    write(root / "features/deep/tandoor.xdl", 'androidLibrary {\n  namespace "keep.deep"\n}\n')
    write(root / "features/deep/src/main/AndroidManifest.xml", "<manifest/>")
    write(root / "features/deep/src/main/java/keep/deep/Deep.java", "package keep.deep;\npublic class Deep { }\n")
    for name, more in (("core", ""), ("leaf", "\n  dependencies { implementation [:projects.core] }"),
                       ("other", "\n  lint { checks [:projects.rules] }")):
        write(root / name / "tandoor.xdl", f'androidLibrary {{\n  namespace "keep.{name}"{more}\n}}\n')
        write(root / name / "src/main/AndroidManifest.xml", "<manifest/>")
        write(root / name / "src/main/res/layout/title.xml", layout(name))
    write(root / "rules/tandoor.xdl", "jvmLibrary {}\n")
    write(root / "rules/src/main/resources/META-INF/services/com.android.tools.lint.client.api.IssueRegistry", "sample.Rule\n")
    rule(root, "First")
    write(root / "core/src/main/java/keep/core/Core.java", """package keep.core;
public class Core { public static int size() { return 1; } }
""")
    write(root / "leaf/src/main/java/keep/leaf/Leaf.java", """package keep.leaf;
public class Leaf { int size() { return keep.core.Core.size(); } }
""")
    write(root / "features/deep/src/main/kotlin/keep/deep/Calls.kt", "package keep.deep\n\nfun calls() = listOf(1)\n")


class Project:
    def __init__(self, prepared, folder, name):
        self.root, self.name = Path(folder).resolve() / "project", name
        self.env = {**ENV, "TANDOOR_CACHE": "off"}
        self.known = {}
        shutil.copytree(prepared, self.root)

    def lint(self, **env):
        r = subprocess.run(COMMAND, cwd=self.root, env={**self.env, **env}, stdout=subprocess.PIPE, text=True)
        report = json.loads(r.stdout)
        assert "reports" in report, report
        assert (r.returncode == 0) == report["ok"], report
        assert {x["module"] for x in report["reports"]} == ALL, report
        return report

    def state(self, report):
        return [(r["module"], r["ok"], r["text"], [(f, Path(f).read_bytes()) for f in r["files"]]) for r in report["reports"]]

    def clean(self):
        """What a run that knows nothing says. It works in the same folder, because reports name it."""
        files = sorted(f for f in self.root.rglob("*") if f.is_file() and ".tandoor" not in f.parts)
        files += sorted(f for f in (self.root.parent / "cache/maven-versions").rglob("*") if f.is_file())
        key = sha256(b"".join(str(f).encode() + b"\0" + sha256(f.read_bytes()).digest() for f in files)).digest()
        if key not in self.known:
            self.known[key] = self.clean_run()
        return self.known[key]

    def clean_run(self):
        known, aside = self.root / ".tandoor", self.root.parent / "aside"
        known.rename(aside)
        try:
            report = self.lint(TANDOOR_CACHE="off")
            assert report["reused"] == 0, report
            return report["ok"], self.state(report)
        finally:
            shutil.rmtree(known)
            aside.rename(known)

    def ran(self):
        """The modules whose command line lint got in its last run."""
        return {":" + p.parts[-3] for p in self.root.glob(".tandoor/debug/*/lint/arguments")}

    def check(self, what, ran, **env):
        for f in self.root.glob(".tandoor/debug/*/lint/arguments*"):
            f.unlink()
        report = self.lint(**env)
        print(f"{self.name}: {what}: ran {sorted(self.ran())}", flush=True)
        assert self.ran() == ran, (what, self.ran(), ran, report["warnings"])
        assert report["reused"] == len(ALL - ran), (what, report)
        # Lint's name for itself is shared by all reports of a JVM, so no report may change it.
        for f in (f for r in report["reports"] for f in r["files"] if f.endswith(".sarif")):
            assert "Android Lint (in cli)" in Path(f).read_text(), (what, f)
        ok, state = self.clean()
        for ours, clean in zip(self.state(report), state):
            for (name, a), (_, b) in zip([("text", ours[2].encode()), *ours[3]], [("text", clean[2].encode()), *clean[3]]):
                difference = unified_diff(b.decode().splitlines(), a.decode().splitlines(), "clean", str(name), lineterm="", n=1)
                assert a == b, "\n".join([f"{what}, {ours[0]}", *list(difference)[:40]])
        assert (report["ok"], self.state(report)) == (ok, state), what
        return report

    def interrupt(self, act):
        """Starts lint and calls `act` with its process as soon as the analysis is at work."""
        for f in self.root.glob(".tandoor/debug/*/lint/arguments*"):
            f.unlink()
        p = subprocess.Popen(COMMAND, cwd=self.root, env=self.env, stdout=subprocess.DEVNULL)
        end = time.monotonic() + 60
        while not self.ran():
            assert p.poll() is None and time.monotonic() < end, "lint did not start"
            time.sleep(0.01)
        act(p)
        p.wait()


def edits(p):
    r = p.root
    p.check("first run", ALL)
    p.check("nothing changed", set())
    source = r / "leaf/src/main/java/keep/leaf/Leaf.java"
    write(source, source.read_text().replace("int size() {", 'int size() { new String("x");'))
    # The app compiles against :leaf, and lint may look into its classes. It never sees :core.
    p.check("a source of :leaf", {":app", ":leaf"})
    source = r / "core/src/main/java/keep/core/Core.java"
    write(source, source.read_text().replace("return 1", "return 2"))
    p.check("a method body in :core", {":core", ":leaf"})
    write(r / "leaf/src/main/res/layout/title.xml", layout("Changed"))
    p.check("a resource without a new name", {":leaf"})
    write(r / "leaf/src/main/AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android">'
          '<uses-permission android:name="android.permission.READ_CONTACTS"/></manifest>')
    # Every library sees what the app may do.
    p.check("a permission in the manifest of :leaf", ALL)
    # Lint gets the app next to each library, and then takes all sources in its folder.
    write(r / "app/src/main/java/keep/app/App.java", "package keep.app;\npublic class App { }\n")
    p.check("a source of :app", ALL - {":deep"})
    # :other has no sources, so lint takes those that another build left in its folder.
    write(r / "other/build/generated/keep/other/Made.java", "package keep.other;\npublic class Made { }\n")
    p.check("a source in the build folder of :other", {":other"})


def settings(p):
    r = p.root
    p.check("first run", ALL)
    write(r / "core/lint.xml", '<lint><issue id="HardcodedText" severity="error"/></lint>')
    failed = p.check("lint.xml of :core", {":core"})
    assert not failed["ok"] and [x["module"] for x in failed["reports"] if not x["ok"]] == [":core"], failed
    again = p.check("a failing result", set())
    assert again["reports"] == failed["reports"] and again["warnings"] == failed["warnings"], again
    (r / "core/lint.xml").unlink()
    assert p.check("without lint.xml", {":core"})["ok"]
    write(r / "app/baseline.xml", """<issues format="6" by="lint 24.0">
  <issue id="HardcodedText" message="Hardcoded string &quot;App&quot;, should use `@string` resource">
    <location file="src/main/res/layout/title.xml" line="2"/>
  </issue>
</issues>
""")
    p.check("the baseline of the app", {":app"})
    rule(r, "Second")
    changed = p.check("a check of the project", {":other"})
    assert any("Second" in x["text"] for x in changed["reports"]), changed
    app = r / "app/tandoor.xdl"
    write(app, app.read_text().replace("lint { ", 'lint { disable ["HardcodedText"], '))
    p.check("the settings of the app", ALL)
    # Lint finds folders with sources by itself, so a file that no compiler sees counts as well.
    write(r / "other/src/main/java/note.txt", "x")
    p.check("a file beside the sources of :other", {":other"})
    write(r / "lint.xml", '<lint><issue id="HardcodedText" severity="error"/></lint>')
    p.check("lint.xml above all modules", ALL)


def gradle(p):
    # Lint compares the version in Gradle's wrapper with the newest that it heard of, which it keeps for some days.
    cache = p.root.parent / "cache"
    p.env["ANDROID_SDK_CACHE_DIR"] = str(cache)
    heard = cache / "maven-versions/repo.gradle.org/maven-metadata.xml"

    def newest(version):
        write(heard, f"<metadata><versioning><versions><version>9.0</version><version>{version}</version></versions></versioning></metadata>")
    newest("9.0")
    p.check("first run", ALL)
    p.check("nothing changed", set())
    newest("9.1")
    p.check("a newer version of Gradle", ALL)
    os.utime(heard, (time.time() - 90000,) * 2)
    p.check("news that are a day older", ALL)
    write(p.root / "gradle/wrapper/gradle-wrapper.properties", wrapper("9.1"))
    p.check("another version in the wrapper", ALL)
    write(p.root / "gradle/libs.versions.toml", '[versions]\nsample = "2"\n')
    p.check("the version catalog", ALL)
    # Lint asks for settings above every file it warns about, also above those it finds by itself.
    write(p.root / "gradle/wrapper/lint.xml", '<lint><issue id="GradleVersion" severity="error"/></lint>')
    p.check("lint.xml beside the wrapper", ALL)
    write(p.root / "gradle/lint.xml", '<lint><issue id="GradleVersion" severity="ignore"/></lint>')
    p.check("lint.xml in the folder of Gradle", ALL)
    write(p.root / "features/deep/src/main/java/keep/deep/Deep.java", "package keep.deep;\npublic class Deep { int a; }\n")
    p.check("a source of :deep", {":app", ":deep"})


def outputs(p):
    lint = p.root / ".tandoor/debug"
    p.check("first run", ALL)
    (lint / "core/lint/results.xml").unlink()
    p.check("a deleted report", {":core"})
    write(lint / "leaf/lint/results.xml", "<issues/>")
    p.check("a report that somebody changed", {":leaf"})
    (lint / "app/lint/kept.json").write_bytes((lint / "app/lint/kept.json").read_bytes()[:-9])
    p.check("half a record", {":app"})
    (lint / "app/lint/results.sarif").unlink()
    p.check("only one of two reports", {":app"})


def resource_keeps(p):
    """Keep lookups of generated strings without hiding unused app strings."""
    app = p.root / "app"
    config = app / "tandoor.xdl"
    config.write_text(config.read_text().replace("androidApplication {", "androidApplication {\n  googleServices {}"))
    write(app / "google-services.json", json.dumps({
        "project_info": {"project_number": "1", "project_id": "probe"},
        "client": [{"client_info": {"mobilesdk_app_id": "1:1:android:abcd",
                                    "android_client_info": {"package_name": "keep.app"}},
                    "api_key": [{"current_key": "test"}]}],
    }))
    # A library brings the local AAR into the app's resource merge.
    leaf = p.root / "leaf"
    config = leaf / "tandoor.xdl"
    config.write_text(config.read_text().replace(":projects.core", '{ files ["lookup.aar"] }, :projects.core'))
    write(app / "src/main/java/keep/app/Main.java", "package keep.app; public class Main {}\n")
    write(app / "src/main/res/values/lookup.xml", """<resources>
  <string name="dynamic_lookup">Read by name</string>
  <string name="unused_control">Never read</string>
</resources>""")
    with ZipFile(leaf / "lookup.aar", "w") as aar:
        aar.writestr("AndroidManifest.xml", '<manifest package="example.lookup"/>')
        aar.writestr("R.txt", "int raw lookup 0x7f010001\nint raw authored 0x7f010002\n")
        aar.writestr("res/raw/lookup.xml",
                     '<resources xmlns:tools="http://schemas.android.com/tools" tools:keep="@string/project_id,@string/optional"/>')
        aar.writestr("res/raw/authored.xml",
                     '<resources xmlns:tools="http://schemas.android.com/tools" tools:keep="@string/dynamic_lookup"/>')
    (p.root / "tandoor.lock").unlink()

    def check(kept, reused):
        report = p.lint()
        assert report["ok"] and report["reused"] == reused, report
        folder = p.root / ".tandoor/debug/app/lint"
        files = [e.get("file") for e in ET.parse(folder / "project.xml").findall("module/resource")]
        assert any(f and f.endswith("/res/raw/lookup.xml") for f in files) == kept, files
        assert not any(f and f.endswith("/res/raw/authored.xml") for f in files), files
        unused = [i.get("message") for i in ET.parse(folder / "results.xml").findall("issue[@id='UnusedResources']")]
        assert any("R.string.unused_control" in m for m in unused), unused
        assert any("R.string.dynamic_lookup" in m for m in unused), unused
        assert any("R.string.project_id" in m for m in unused) != kept, unused
        return p.state(report)

    before = check(True, 0)
    assert check(True, len(ALL)) == before
    overlay = app / "src/debug/res/raw/lookup.txt"
    write(overlay, "The app replaces the AAR file.")
    changed = check(False, len(ALL) - 1)
    assert p.clean_run() == (True, changed)
    overlay.unlink()
    assert check(True, len(ALL) - 1) == before


def interrupted(p):
    p.check("first run", ALL)
    source = p.root / "core/src/main/java/keep/core/Core.java"
    write(source, source.read_text().replace("return 1", "return 2"))
    p.interrupt(lambda process: process.kill())
    p.check("after a run that was killed", {":core", ":leaf"})
    # What lint says about a file that changes under it belongs to no state.
    text = layout("Before")
    write(p.root / "core/src/main/res/layout/title.xml", text)
    p.interrupt(lambda _: write(p.root / "core/src/main/res/layout/title.xml", layout("Meanwhile")))
    p.check("after an edit during a run", {":core"})
    write(p.root / "core/src/main/res/layout/title.xml", text)
    p.check("the text from before that edit", {":core"})


def restored(p):
    # A new machine with the same folders gets the results from the action cache, and other folders do not.
    store, lint = {"TANDOOR_CACHE": "on"}, p.root / ".tandoor/debug"
    p.check("with an empty action cache", ALL, **store)
    shutil.rmtree(lint.parent)
    p.check("restored in a new checkout", set(), **store)
    (lint / "core/lint/results.xml").unlink()
    p.check("a deleted report, restored", set(), **store)
    source = p.root / "core/src/main/java/keep/core/Core.java"
    write(source, source.read_text().replace("return 1", "return 3"))
    p.check("an edit with the action cache", {":core", ":leaf"}, **store)
    shutil.rmtree(lint.parent)
    p.root.rename(p.root.with_name("moved"))
    p.root = p.root.with_name("moved")
    p.check("another folder", ALL, **store)


def checks(p):
    p.check("first run", ALL)

    every_time = again_and_again(p)
    every_time("a check that reads the clock", "if (System.currentTimeMillis() == 0) return;", "System.currentTimeMillis")
    every_time("a check that reads files", 'if (new java.io.File("/tandoor").exists()) return;', "File.exists")
    p.check("a variable that lint reads", ALL, LINT_PRINT_STACKTRACE="false")
    p.check("without it", ALL)


def again_and_again(p):
    def every_time(what, body, why):
        rule(p.root, "Third", body)
        for run in ("first", "again"):
            report = p.check(f"{what}, {run}", {":other"})
            assert any("Third" in x["text"] for x in report["reports"]), report
        assert any(why in w for w in report["warnings"]), report["warnings"]
    return every_time


def days(p):
    # The key asks `date`, so another one stands for another day.
    tools = p.root.parent / "tools"

    def day(text):
        write(tools / "date", f"#!/bin/sh\necho {text}\n")
        (tools / "date").chmod(0o755)
        return {"PATH": f"{tools}{os.pathsep}{p.env['PATH']}"}
    p.check("first run", ALL)
    p.check("another day", set(), **day("2031-05-06"))
    write(p.root / "leaf/src/main/res/xml/net.xml", """<network-security-config><domain-config><domain>sample.org</domain>
  <pin-set expiration="2020-01-01"><pin digest="SHA-256">7HIpactkIAq2Y49orFOOQKurWxmmSFZhBCoQYcRhJ3Y=</pin></pin-set></domain-config></network-security-config>
""")
    # The name of the file is new in the classes of :leaf.
    p.check("a pin that expires", {":app", ":leaf"}, **day("2031-05-06"))
    p.check("the same day", set(), **day("2031-05-06"))
    p.check("the day after", {":leaf"}, **day("2031-05-07"))


def kotlin(p):
    # In the shared process, lint is asked only once which method of a jar a Kotlin symbol stands for. These have many of the
    # same name, and some checks go by which one it is. The SDK's script knows nothing of that.
    calls = "\n".join(f"""
fun calls{i}(list: MutableList<Int>, text: String?, numbers: LongArray): Any {{
    println(1); println(2L); println("x"); println()
    val first = list.removeFirst() + list.removeLast()
    val largest = maxOf(1, 2) + maxOf(1L, 2L) + maxOf(1.0, 2.0, 3.0) + maxOf(first, {i}, 3, 4)
    val sum = numbers.sumOf {{ it * 2 }} + list.sumOf {{ it * 2.0 }} + list.sumOf {{ it }}
    val shown = "%d".format(first) + "%d".format(null, first) + String.format("%d", first) + text.orEmpty().format()
    android.util.Log.d("tag", shown, IllegalStateException())
    java.util.List.of(1, 2).stream().toList()
    return listOf(largest, sum, listOf(1), listOf<Int>(), arrayOf(1).toList(), intArrayOf(1).toList().first() to numbers.first {{ it > 1 }})
}}""" for i in range(3))
    write(p.root / "features/deep/src/main/kotlin/keep/deep/Calls.kt", "package keep.deep\n" + calls + "\n")
    seen = p.root.parent / "classes"
    shared = p.check("Kotlin calls", ALL, LINT_OPTS=f"-Xlog:class+load:file={seen}")
    assert "LintMemo$Question" in seen.read_text(), "lint was asked every time"
    for f in p.root.glob(".tandoor/debug/*/lint/arguments*"):
        f.unlink()
    # Only a shell can take this apart, so each command line gets the script.
    alone = p.lint(LINT_OPTS='"-Xmx1g"')
    assert alone["reused"] == 0 and not p.ran(), alone
    assert p.state(shared) == p.state(alone)
    text = "".join(r["text"] for r in shared["reports"])
    for issue in ("NewApi", "DefaultLocale"):
        assert f"[{issue}]" in text, text


def compiler(p):
    """The same classes and lint results with a separate compiler for Metro and with one shared compiler."""
    project = p.root / "tandoor.xdl"
    project.write_text(project.read_text().replace('kotlin "2.3.0"', 'kotlin "2.5.0"'))
    leaf = p.root / "leaf/tandoor.xdl"
    leaf.write_text(leaf.read_text().replace("androidLibrary {", 'androidLibrary {\n  metro { version "1.6.1" }'))
    sources = p.root / "leaf/src/main/kotlin"
    write(sources / "Service.kt", """package keep.leaf
import dev.zacsweers.metro.Inject
@Inject class Service
""")
    # Cross the project threshold while staying below lint's per-file size limit.
    for i in range(16):
        write(sources / f"Padding{i}.kt", "package keep.leaf\n// " + "x" * (256 * 1024) + "\n")
    baseline = p.root / "app/baseline.xml"
    before = baseline.read_bytes()
    outputs = p.root / ".tandoor"
    (p.root / "tandoor.lock").unlink()
    seed = subprocess.run(["tandoor", "lint", "--once", "--json"], cwd=p.root, env=p.env, stdout=subprocess.PIPE, text=True)
    assert seed.returncode == 0, seed.stdout[:4000]

    def clean(threads):
        shutil.rmtree(outputs)
        report = p.lint(TANDOOR_THREADS=str(threads), TANDOOR_HEAP="6g",
                        TANDOOR_JAVA_OPTIONS="-Xlog:class+load=info:file=.tandoor/compiler-%p.log")
        loads = sum(log.read_bytes().count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:")
                    for log in outputs.glob("compiler-*.log"))
        assert report["ok"] and report["reused"] == 0 and baseline.read_bytes() == before
        classes = {f: f.read_bytes() for f in outputs.rglob("*.class")}
        assert any(f.name == "Service.class" for f in classes)
        return loads, (classes, report, p.state(report))

    separate, reference = clean(2)
    shared, actual = clean(4)
    assert separate == 2, separate
    assert actual == reference
    # The four-CPU hosted runner must exercise sharing. A local CPU quota can keep it off.
    if os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted":
        assert shared == 1, shared


def pages(p):
    """Check the SDK lint JVM itself and compare all diagnostics with huge pages turned off."""
    policy = Path("/sys/kernel/mm/transparent_hugepage/enabled")
    if not sys.platform.startswith("linux"):
        return
    try:
        available = "[madvise]" in policy.read_text().split()
    except OSError:
        available = False
    inherited = " ".join(p.env.get(k, "") for k in ("JAVA_OPTS", "LINT_OPTS", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "_JAVA_OPTIONS"))
    if "-XX:+UseTransparentHugePages" in inherited:
        return  # The test cannot observe Tandoor choosing to leave it off.
    explicit = any(name in inherited for name in ("UseTransparentHugePages", "UseLargePages", "LargePageSizeInBytes", "UseHugeTLBFS", "UseSHM"))
    outputs = p.root / ".tandoor"
    inputs = {path: path.read_bytes() for path in [p.root / "app/baseline.xml", p.root / "tandoor.lock"]}

    def clean(threads, extra="", **env):
        shutil.rmtree(outputs, ignore_errors=True)
        options = p.env.get("LINT_OPTS", "") + " -XX:+PrintCommandLineFlags " + extra
        report = p.lint(TANDOOR_THREADS=str(threads), LINT_OPTS=options, **env)
        assert report["ok"] and report["reused"] == 0
        flags = (outputs / "debug/lint-jobs.log").read_text().split()
        assert "-XX:+PrintCommandLineFlags" in flags
        # The shared lint JVM gets one GiB per concurrent report plus one.
        requested = "-XX:+UseTransparentHugePages" in flags
        if extra or env or threads == 2 or not available or explicit:
            assert not requested
        elif "-Xmx" not in inherited and "MaxHeapSize" not in inherited:
            heap = next(int(f.split("=")[1]) for f in flags if f.startswith("-XX:MaxHeapSize="))
            assert requested == (heap >= 4 * 1024**3)
        files = {f: f.read_bytes() for pattern in ("lint/arguments.code", "lint/arguments.text", "*baseline*.xml")
                 for f in outputs.rglob(pattern)}
        assert len([f for f in files if f.suffix == ".code"]) == len(ALL)
        assert all(path.read_bytes() == content for path, content in inputs.items())
        return report, p.state(report), files

    reference = clean("", "-XX:-UseTransparentHugePages")
    if not explicit:
        assert clean("", _JAVA_OPTIONS=p.env.get("_JAVA_OPTIONS", "") + " -XX:LargePageSizeInBytes=2m") == reference
    assert clean(2) == reference
    assert clean("") == reference


def surprises(p):
    p.check("first run", ALL)
    # Nothing in the file gives this one away. Java asks for a proxy before it connects.
    rule(p.root, "Fourth", """try {
        Object url = Class.forName("java.n" + "et.URL").getConstructor(String.class).newInstance("http://127.0.0.1:9/");
        url.getClass().getMethod("openStream").invoke(url);
    } catch (ReflectiveOperationException e) { }""")
    for run in ("first", "again"):
        p.check(f"a check that connects, {run}", {":other"})
    # A check that breaks down in the shared process is looked at again, and nobody knows whether it did so there too.
    rule(p.root, "Fifth", 'if (Thread.currentThread().getName().startsWith("lint-")) throw new IllegalStateException("shared");')
    for run in ("first", "again"):
        report = p.check(f"a check that breaks down, {run}", {":other"})
        assert any("process of its own" in w for w in report["warnings"]), report["warnings"]
    rule(p.root, "Sixth")
    p.check("a check without any of this", {":other"})
    p.check("nothing changed", set())


GROUPS = {f.__name__: f for f in (edits, settings, gradle, outputs, resource_keeps, interrupted, restored, checks, days, kotlin, surprises, compiler, pages)}


def main(names):
    with TemporaryDirectory() as directory:
        # Once with a network, for the lock and the files that everybody shares.
        prepared = Path(directory) / "prepared"
        fixture(prepared)
        subprocess.run(["tandoor", "lint", "--json", "--once"], cwd=prepared, env=ENV, stdout=subprocess.DEVNULL, check=True)
        shutil.rmtree(prepared / ".tandoor")

        def run(name):
            GROUPS[name](Project(prepared, Path(directory) / name, name))
            print(name, "passed", flush=True)

        with ThreadPoolExecutor(min(3, max(1, os.cpu_count() // 2))) as pool:
            for done in [pool.submit(run, n) for n in names or GROUPS]:
                done.result()


if __name__ == "__main__":
    main(sys.argv[1:])
