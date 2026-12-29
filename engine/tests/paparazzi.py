"""Verify Paparazzi host tests against Gradle and an independent clean build."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET
from zipfile import ZipFile

from aidl_apt import tandoor, sha256, tree_hashes

VERSION = "2.0.0-alpha05.1"
LAYOUTLIB = "16.2.3"


def project(root):
    """A synthetic library whose picture depends on every kind of resource input."""
    def write(name, body):
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)
        return path

    write("settings.gradle", """\
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "shots"
include ":ui", ":theme", ":base", ":plain"
""")
    write("gradle.properties", """\
android.useAndroidX=true
org.gradle.jvmargs=-Xmx1500m
app.cash.paparazzi.maxPercentDifferenceDefault=0.5
""")
    write("build.gradle", f"""\
buildscript {{
    repositories {{ google(); mavenCentral() }}
    dependencies {{
        classpath "com.android.tools.build:gradle:9.5.3"
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.0"
        classpath "app.cash.paparazzi:paparazzi-gradle-plugin:{VERSION}"
    }}
}}
""")
    library = """\
android {{
    namespace "{0}"
    compileSdk 36
    defaultConfig {{ minSdk 28 }}
    compileOptions {{ sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }}
}}
"""
    write("ui/build.gradle", """\
plugins { id "com.android.library"; id "app.cash.paparazzi" }
""" + library.format("ex.ui") + """\
android.defaultConfig { resValue "string", "made", "generated" }
android.buildFeatures { resValues true }
dependencies {
    implementation project(":theme")
    implementation project(":plain")
    implementation "androidx.core:core:1.17.0"
    testImplementation "junit:junit:4.13.2"
    constraints.add("testImplementation", "com.google.guava:guava") {
        attributes { attribute(TargetJvmEnvironment.TARGET_JVM_ENVIRONMENT_ATTRIBUTE,
            objects.named(TargetJvmEnvironment, TargetJvmEnvironment.STANDARD_JVM)) }
    }
}
""")
    write("theme/build.gradle", 'plugins { id "com.android.library" }\n' + library.format("ex.theme")
          + 'dependencies { api project(":base") }\n')
    write("base/build.gradle", 'plugins { id "com.android.library" }\n' + library.format("ex.base"))
    write("plain/build.gradle", 'plugins { id "java-library" }\njava { sourceCompatibility = 17; targetCompatibility = 17 }\n')
    write("plain/src/main/java/ex/plain/Plain.java", "package ex.plain;\npublic class Plain { public static int size() { return 24; } }\n")

    def values(module, kind, **items):
        body = "".join(f'  <{k.split("_")[0]} name="{k.split("_", 1)[1]}">{v}</{k.split("_")[0]}>\n' for k, v in items.items())
        return write(f"{module}/src/{kind}/res/values/values.xml", f"<resources>\n{body}</resources>\n")

    values("base", "main", color_paper="#ffeeee", color_ink="#101010", string_word="base")
    values("theme", "main", color_paper="#eeffee", string_word="theme main", dimen_gap="8dp")
    # A styleable of two modules has the attributes of both in the merged class R.
    for module, attributes in [("base", '<attr name="wide" format="dimension"/>'),
                               ("theme", '<attr name="gap" format="dimension"/><attr name="android:text"/>')]:
        write(f"{module}/src/main/res/values/attrs.xml",
              f'<resources><declare-styleable name="Card">{attributes}</declare-styleable></resources>')
    # The debug source set wins over main, and theme wins over base.
    values("theme", "debug", string_word="theme debug")
    values("ui", "main", string_own="own", color_line="#0000ff")
    values("ui", "debug", color_line="#ff0000")
    write("base/src/main/assets/note.txt", "from base")
    write("theme/src/main/assets/note.txt", "from theme")
    write("theme/src/debug/assets/note.txt", "from theme debug")
    # Paparazzi looks up a library's own assets weakest first.
    write("ui/src/main/assets/own.txt", "own main")
    write("ui/src/debug/assets/own.txt", "own debug")
    write("ui/src/main/java/ex/ui/Text.java", """\
package ex.ui;
import android.content.Context;
import java.io.*;
public class Text {
    public static String of(Context c) {
        try {
            return c.getString(ex.theme.R.string.word) + "|" + c.getString(R.string.own) + "|" + c.getString(R.string.made)
                + "|" + asset(c, "note.txt") + "|" + asset(c, "own.txt");
        } catch (IOException e) { throw new UncheckedIOException(e); }
    }
    static String asset(Context c, String name) throws IOException {
        try (var in = c.getAssets().open(name)) { return new String(in.readAllBytes()); }
    }
}
""")
    write("ui/src/test/java/ex/ui/ScreenTest.java", """\
package ex.ui;
import android.graphics.Typeface;
import android.widget.TextView;
import androidx.core.content.res.ResourcesCompat;
import app.cash.paparazzi.Paparazzi;
import org.junit.*;
public class ScreenTest {
    @Rule public Paparazzi paparazzi = new Paparazzi();
    @Test public void screen() {
        var c = paparazzi.getContext();
        System.out.println("TEXT " + Text.of(c));
        // Without the changed ResourcesCompat, this font has no path that starts with res/.
        Typeface font = ResourcesCompat.getFont(c, R.font.plain);
        Assert.assertNotNull(font);
        var view = new TextView(c);
        view.setText(Text.of(c));
        view.setTypeface(font);
        view.setTextSize(ex.plain.Plain.size());
        view.setTextColor(c.getColor(R.color.line));
        view.setBackgroundColor(c.getColor(ex.base.R.color.paper));
        paparazzi.snapshot(view, "screen");
    }
}
""")
    write("ui/src/test/java/ex/ui/PlainTest.java", """\
package ex.ui;
import java.security.MessageDigest;
import java.util.*;
import org.junit.*;
public class PlainTest {
    @Test public void inputs() throws Exception {
        Assert.assertEquals("legacy", System.getProperty("paparazzi.reportType"));
        var all = new TreeMap<String, String>();
        System.getProperties().forEach((k, v) -> { if (k.toString().contains("paparazzi")) all.put(k.toString(), v.toString()); });
        all.forEach((k, v) -> System.out.println("PROPERTY " + k + "=" + v));
        for (var p : List.of("ex.ui", "ex.theme", "ex.base", "androidx.core", "androidx.startup")) {
            var names = new TreeMap<String, String>();
            for (var type : Class.forName(p + ".R").getDeclaredClasses()) for (var f : type.getFields()) {
                var v = f.get(null);
                names.put(type.getSimpleName() + "." + f.getName(), v instanceof int[] a ? Arrays.toString(a) : v.toString());
            }
            System.out.println("R " + p + " " + names);
        }
        try (var in = PlainTest.class.getResourceAsStream("/androidx/core/content/res/ResourcesCompat.class")) {
            System.out.println("CLASS " + HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(in.readAllBytes())));
        }
    }
}
""")
    return write


def layoutlib_font(root, gradle, write):
    """Resolve the fixture font through the owning project, even on a cold runner."""
    probe = write("font.gradle", """gradle.beforeProject { p ->
    if (p.path == ":ui") {
        p.tasks.register("locateLayoutlib") { task ->
            task.inputs.files(p.configurations.getByName("layoutlibRuntime"))
            task.doLast {
                p.rootProject.file("runtime.txt").text = task.inputs.files.singleFile.absolutePath
            }
        }
    }
}
""")
    subprocess.run([gradle, "-q", "--no-daemon", "--no-configuration-cache", "-I", probe,
                    ":ui:locateLayoutlib"], cwd=root, check=True)
    jar = Path((root / "runtime.txt").read_text())
    assert jar.name.startswith(f"layoutlib-runtime-{LAYOUTLIB}-"), jar
    with ZipFile(jar) as z:
        return z.read("data/fonts/CutiveMono.ttf")


# Each has the plugin and changes one thing that Tandoor would not reproduce.
ALTERED = {
    "resources": ("moduleResourceDirs of its resource task was changed",
                  'gradle.projectsEvaluated { tasks.getByName("preparePaparazziDebugResources").moduleResourceDirs.add("extra") }'),
    "setting": ("aarAssetDirs of its resource task was changed",
                'gradle.projectsEvaluated { tasks.getByName("preparePaparazziDebugResources").aarAssetDirs.set(["extra"]) }'),
    "action": ("the unit tests have actions of their own",
               'tasks.withType(Test).configureEach { doFirst { systemProperty "paparazzi.layoutlib.runtime.root", "other" } }'),
    "writer": ("its resource task has other actions, conditions or dependencies",
               'tasks.matching { it.name == "preparePaparazziDebugResources" }.configureEach { doLast { paparazziResources.get().asFile.text = "{}" } }'),
    "packages": ("the inputs or the output of its resource task were changed",
                 'tasks.matching { it.name == "preparePaparazziDebugResources" }.configureEach { artifactFiles.from("extra.txt") }'),
}


def altered(root, write):
    template = (root / "ui/build.gradle").read_text().replace("ex.ui", "ex.altered")
    for name, (_, script) in ALTERED.items():
        write(f"{name}/build.gradle", template + script + "\n")
        write(f"{name}/src/main/res/values/values.xml", '<resources><string name="a">a</string></resources>')
        write(f"{name}/src/test/java/ex/A.java", "package ex; public class A { @org.junit.Test public void a() { } }")
    settings = root / "settings.gradle"
    settings.write_text(settings.read_text() + "include " + ", ".join(f'":{n}"' for n in ALTERED) + "\n")


def said(text):
    """What the tests printed: everything that must be the same with Gradle, and the properties."""
    lines = [l for l in text.splitlines() if re.match(r"(TEXT|R|CLASS) ", l)]
    return sorted(lines), dict(l[9:].split("=", 1) for l in text.splitlines() if l.startswith("PROPERTY "))


def printed(results):
    return "\n".join(ET.parse(f).getroot().findtext("system-out") or "" for f in results.glob("*.xml"))


def images(report):
    return {p.name: sha256(p) for p in (report / "images").glob("*.png")}


def resources(config, project, store):
    """The list of resources without the places that differ between the tools."""
    def module(path):
        return next(m for m in ("theme", "base") if m in Path(path).parts)

    own = [d for d in config["projectAssetDirs"] if d.startswith("src/")]
    return {
        **{k: config[k] for k in ("mainPackage", "targetSdkVersion", "resourcePackageNames")},
        "sourceRes": [d for d in config["projectResourceDirs"] if d.startswith("src/")],
        "res": [tree_hashes(project / d) for d in config["projectResourceDirs"] if (project / d).is_dir() and "generated" not in d],
        "modules": list(dict.fromkeys(module(d) for d in config["moduleResourceDirs"])),
        "aars": [tree_hashes(store / d) for d in config["aarExplodedDirs"]],
        "assets": own,
        # Compared as files: these are merged by both tools.
        "moduleAssets": [tree_hashes(project / d) for d in config["projectAssetDirs"] if d not in own],
        "aarAssets": [tree_hashes(store / d) for d in config["aarAssetDirs"]],
    }


def check(root, gradle):
    write = project(root)
    font = root / "ui/src/main/res/font/plain.ttf"
    font.parent.mkdir(parents=True)
    font.write_bytes(layoutlib_font(root, gradle, write))
    model = root / "model.json"
    init = Path(__file__).resolve().parents[1] / "import/model.init.gradle"

    def run_gradle(*tasks):
        subprocess.run([gradle, "-q", "--no-daemon", "--no-configuration-cache", "-I", init, "tandoorModel", *tasks],
                       cwd=root, check=True, env=dict(os.environ, TANDOOR_VARIANT="debug", TANDOOR_MODEL=str(model)))
        return {m["path"]: m for m in json.loads(model.read_text())["modules"]}

    def with_gradle():
        # Paparazzi appends to the report. Element X clears it before each execution.
        report = root / "ui/build/reports/paparazzi/debug"
        if report.exists():
            shutil.rmtree(report)
        found = run_gradle(":ui:testDebugUnitTest")
        config = json.loads((root / "ui/build/intermediates/paparazzi/debug/resources.json").read_text())
        home = Path(os.environ.get("GRADLE_USER_HOME", Path.home() / ".gradle"))
        return found, (said(printed(root / "ui/build/test-results/testDebugUnitTest")), images(report), resources(config, root / "ui", home))

    def with_tandoor(out=root / ".tandoor", *, offline=True):
        report = tandoor(root, "test", ":ui", "--locked", *(["--offline"] if offline else []), "--once", env={"TANDOOR_OUT": str(out)})
        at = out / "debug/ui@test"
        config = json.loads((at / "paparazzi/resources.json").read_text())
        store = Path(os.environ.get("TANDOOR_STORE", Path.home() / ".cache/tandoor"))
        return report, (said(printed(at / "results")), images(at / "paparazzi/report"), resources(config, root / "ui", store))

    def same(ours, gradle):
        (our_lines, our_properties), (lines, properties) = ours[0], gradle[0]
        assert len(lines) == 7 and our_lines == lines, (our_lines, lines)
        folders = {k for k in properties if k.endswith((".dir", ".root", ".resources"))}
        assert len(folders) == 9 and folders == {k for k in our_properties if k.endswith((".dir", ".root", ".resources"))}, our_properties
        assert {k: v for k, v in properties.items() if k not in folders} == {k: v for k, v in our_properties.items() if k not in folders}
        for k in ("paparazzi.project.dir", "paparazzi.snapshot.dir"):
            assert properties[k] == our_properties[k], k
        assert len(gradle[1]) == 1 and ours[1] == gradle[1], (ours[1], gradle[1])
        for k, v in gradle[2].items():
            assert ours[2][k] == v, (k, ours[2][k], v)

    found, reference = with_gradle()
    assert found[":ui"]["paparazzi"]["packages"], found[":ui"]
    tandoor(root, "import", "--model", model, "--variant", "debug")
    assert "paparazzi" in (root / "ui/tandoor.xdl").read_text()
    lock = (root / "tandoor.lock").read_text()
    assert f"paparazzi-gradle-plugin-{VERSION}.jar" in lock and all(f"layoutlib-runtime-{LAYOUTLIB}-{c}.jar" in lock for c in ("mac", "mac-arm", "linux"))
    _, ours = with_tandoor(offline=False)
    same(ours, reference)
    print("resource list, class bytes, R classes, JVM properties and picture match Gradle")

    def reused(report):
        module, = report["modules"]
        assert module["module"] == ":ui" and module["passed"] == 2, module
        return module["same"]

    assert reused(with_tandoor()[0])
    next((root / ".tandoor/debug/ui@test/paparazzi/report/images").glob("*.png")).unlink()
    report, restored = with_tandoor()
    assert not reused(report)
    same(restored, reference)
    edits = [
        lambda: write("theme/src/debug/res/values/values.xml", '<resources><string name="word">edited</string></resources>'),
        lambda: write("theme/src/debug/assets/note.txt", "from another theme"),
        # Without these, main and the module below show through.
        lambda: (root / "theme/src/debug/assets/note.txt").unlink(),
        lambda: write("theme/src/main/res/values/values.xml", "<resources><dimen name=\"gap\">9dp</dimen></resources>"),
        lambda: shutil.rmtree(root / "ui/src/debug"),
        lambda: write("base/src/main/res/values/values.xml", '<resources><color name="paper">#aabbcc</color><color name="ink">#fff</color><color name="added">#000</color><string name="word">b</string></resources>'),
    ]
    pictures = {json.dumps(ours[1])}
    for i, edit in enumerate(edits):
        edit()
        report, now = with_tandoor()
        assert not reused(report), i
        _, clean = with_tandoor(root / f"clean{i}")
        for (_, properties), out in ((now[0], root / ".tandoor"), (clean[0], root / f"clean{i}")):
            for k, v in properties.items():
                properties[k] = v.replace(str(out), "OUT")
        assert now == clean, i
        shutil.rmtree(root / f"clean{i}")
        pictures.add(json.dumps(now[1]))
    assert len(pictures) == len(edits) + 1, pictures
    _, reference = with_gradle()
    same(with_tandoor()[1], reference)
    print(f"{len(edits)} edits match clean runs, and Gradle after the last")

    def clear_import():
        # A stale XDL graph must not be the reason the new Gradle build is refused.
        for module in ("ui", "theme", "base", "plain", "."):
            (root / module / "tandoor.xdl").unlink()
        (root / "tandoor.lock").unlink()
        shutil.rmtree(root / ".tandoor")

    clear_import()
    # The same classes from another JAR.
    cache = Path(os.environ.get("GRADLE_USER_HOME", Path.home() / ".gradle")) / "caches/modules-2/files-2.1/app.cash.paparazzi/paparazzi-gradle-plugin"
    shutil.copy(next((cache / VERSION).glob(f"*/paparazzi-gradle-plugin-{VERSION}.jar")), root / "altered.jar")
    with ZipFile(root / "altered.jar", "a") as z:
        z.writestr("altered.txt", "altered")
    build = root / "build.gradle"
    original = build.read_text()
    build.write_text(original.replace("    dependencies {\n", '    dependencies {\n        classpath files("altered.jar")\n'))
    found = run_gradle()
    assert found[":ui"]["paparazzi"]["plugin"] == sha256(root / "altered.jar"), found[":ui"]["paparazzi"]
    errors = "\n".join(e["message"] for e in tandoor(root, "import", "--model", model, "--variant", "debug", ok=False)["errors"])
    assert re.search(r":ui: testDebugUnitTest requires[^\n]*the plugin is not the reviewed", errors), errors
    build.write_text(original)
    (root / "altered.jar").unlink()
    clear_import()
    altered(root, write)
    run_gradle()
    errors = "\n".join(e["message"] for e in tandoor(root, "import", "--model", model, "--variant", "debug", ok=False)["errors"])
    for name, (why, _) in ALTERED.items():
        assert re.search(rf":{name}: testDebugUnitTest requires preparePaparazziDebugResources[^\n]*{re.escape(why)}", errors), (name, errors)
    assert ":ui: test" not in errors, errors
    print(f"{len(ALTERED)} altered tasks and an altered plugin are refused")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    with TemporaryDirectory() as directory:
        check(Path(directory).resolve(), parser.parse_args().gradle_home.resolve() / "bin/gradle")
