"""End-to-end verification of Android Data Binding: engine builds, incremental parity and Gradle import."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")

ENGINE = Path(__file__).resolve().parents[1]
AGP = "9.3.2"
KOTLIN = "2.3.0"
ANDROID = 'xmlns:android="http://schemas.android.com/apk/res/android"'
AUTO = 'xmlns:app="http://schemas.android.com/apk/res-auto"'

# An application and a library with data binding, one below it that the application does not see, and a library that only has view binding.
SOURCES = {
    "base/src/main/AndroidManifest.xml": "<manifest/>\n",
    "base/src/main/java/ex/base/Clock.java": """\
package ex.base;

import androidx.databinding.BaseObservable;
import androidx.databinding.Bindable;

public class Clock extends BaseObservable {
    private int ticks;
    @Bindable public int getTicks() { return ticks; }
    public void tick() { ticks++; notifyPropertyChanged(BR.ticks); }
}
""",
    "base/src/main/res/values/strings.xml": """\
<resources>
    <string name="base_prefix">Note: </string>
</resources>
""",
    # Its class has a name and a package of its own.
    "base/src/main/res/layout/base_note.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<layout {ANDROID}>
    <data class="ex.base.ui.NoteView">
        <variable name="caption" type="String"/>
        <variable name="clock" type="ex.base.Clock"/>
    </data>
    <TextView android:layout_width="wrap_content" android:layout_height="wrap_content"
        android:text="@{{@string/base_prefix + caption + clock.ticks}}"/>
</layout>
""",
    "lib/src/main/AndroidManifest.xml": "<manifest/>\n",
    "lib/src/main/java/ex/lib/User.java": """\
package ex.lib;

import androidx.databinding.BaseObservable;
import androidx.databinding.Bindable;

public class User extends BaseObservable {
    private String name;
    private int visits;

    public User(String name) { this.name = name; }

    @Bindable public String getName() { return name; }
    public void setName(String name) { this.name = name; notifyPropertyChanged(BR.name); }
    @Bindable public int getVisits() { return visits; }
    public void setVisits(int visits) { this.visits = visits; notifyPropertyChanged(BR.visits); }
}
""",
    "lib/src/main/java/ex/lib/Adapters.java": """\
package ex.lib;

import android.widget.TextView;
import androidx.databinding.BindingAdapter;
import androidx.databinding.BindingConversion;

public final class Adapters {
    private Adapters() { }

    @BindingAdapter(value = {"badge", "badgeSuffix"}, requireAll = false)
    public static void badge(TextView view, String badge, String suffix) {
        view.setContentDescription(badge + (suffix == null ? "" : suffix));
    }

    @BindingConversion
    public static String join(java.util.List<String> all) { return String.join(",", all); }
}
""",
    "lib/src/main/java/ex/lib/Labels.kt": """\
package ex.lib

object Labels {
    @JvmStatic fun shout(text: String?): String = (text ?: "nobody").uppercase()
}
""",
    "lib/src/main/res/values/strings.xml": """\
<resources>
    <string name="lib_visits">%1$d visits</string>
    <string name="lib_title">Card</string>
</resources>
""",
    "lib/src/main/res/layout/lib_card.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<layout {ANDROID} {AUTO}>
    <data>
        <import type="ex.lib.Labels"/>
        <variable name="user" type="ex.lib.User"/>
    </data>
    <LinearLayout android:layout_width="match_parent" android:layout_height="wrap_content">
        <TextView android:id="@+id/card_name" android:layout_width="wrap_content" android:layout_height="wrap_content"
            android:text="@{{Labels.shout(user.name)}}" app:badge="@{{user.name}}"/>
        <TextView android:layout_width="wrap_content" android:layout_height="wrap_content"
            android:text="@{{@string/lib_visits(user.visits)}}" android:hint="@{{@string/base_prefix}}"/>
        <include layout="@layout/base_note" app:caption="@{{user.name}}"/>
    </LinearLayout>
</layout>
""",
    "plain/src/main/AndroidManifest.xml": "<manifest/>\n",
    "plain/src/main/java/ex/plain/Plain.kt": """\
package ex.plain

import android.view.LayoutInflater
import ex.plain.databinding.PlainRowBinding

object Plain { fun row(inflater: LayoutInflater): PlainRowBinding = PlainRowBinding.inflate(inflater) }
""",
    "plain/src/main/res/layout/plain_row.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<TextView {ANDROID} android:id="@+id/row_text" android:layout_width="wrap_content" android:layout_height="wrap_content"/>
""",
    "app/src/main/AndroidManifest.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<manifest {ANDROID}>
    <application android:label="Binding">
        <activity android:name=".MainActivity" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN"/>
                <category android:name="android.intent.category.LAUNCHER"/>
            </intent-filter>
        </activity>
    </application>
</manifest>
""",
    "app/src/main/java/ex/app/MainActivity.kt": """\
package ex.app

import android.app.Activity
import android.os.Bundle
import androidx.databinding.DataBindingUtil
import ex.app.databinding.ActivityMainBinding
import ex.app.databinding.RowBinding
import ex.app.databinding.SimpleBinding
import ex.lib.User
import ex.plain.Plain

class MainActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val binding: ActivityMainBinding = DataBindingUtil.setContentView(this, R.layout.activity_main)
        val user = User("Ada")
        binding.user = user
        binding.handler = Handler()
        binding.root.tag = arrayOf(
            RowBinding.inflate(layoutInflater).also { it.label = "row"; it.executePendingBindings() },
            SimpleBinding.inflate(layoutInflater).simpleText,
            Plain.row(layoutInflater).rowText,
            binding.card.cardName,
            Rows.count(layoutInflater),
        )
        user.visits = 3
    }
}
""",
    "app/src/main/java/ex/app/Handler.java": """\
package ex.app;

import android.view.View;

public class Handler {
    public void onSave(View view) { view.setEnabled(false); }
    public boolean onHold(View view, String name) { return name != null; }
}
""",
    "app/src/main/java/ex/app/Rows.java": """\
package ex.app;

import android.view.LayoutInflater;
import ex.app.databinding.RowBinding;

final class Rows {
    private Rows() { }
    static int count(LayoutInflater inflater) {
        RowBinding row = RowBinding.inflate(inflater);
        row.setVariable(BR.label, "java");
        return row.getRoot().getId();
    }
}
""",
    "app/src/main/res/values/strings.xml": """\
<resources>
    <string name="save">Save</string>
</resources>
""",
    "app/src/main/res/layout/activity_main.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<layout {ANDROID} {AUTO}>
    <data>
        <variable name="user" type="ex.lib.User"/>
        <variable name="handler" type="ex.app.Handler"/>
    </data>
    <LinearLayout android:layout_width="match_parent" android:layout_height="match_parent" android:orientation="vertical">
        <include android:id="@+id/card" layout="@layout/lib_card" app:user="@{{user}}"/>
        <EditText android:id="@+id/edit" android:layout_width="match_parent" android:layout_height="wrap_content"
            android:text="@={{user.name}}" app:badge="@{{user.name}}" app:badgeSuffix="@{{`!`}}"/>
        <Button android:id="@+id/save" android:layout_width="wrap_content" android:layout_height="wrap_content"
            android:text="@{{user.visits > 2 ? @string/save : @string/lib_title}}" android:onClick="@{{handler::onSave}}"
            android:onLongClick="@{{(v) -> handler.onHold(v, user.name)}}"/>
        <include android:id="@+id/plain" layout="@layout/plain_row"/>
    </LinearLayout>
</layout>
""",
    "app/src/main/res/layout/row.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<layout {ANDROID}>
    <data><variable name="label" type="String"/></data>
    <TextView android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="@{{label}}"/>
</layout>
""",
    "app/src/main/res/layout-land/row.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<layout {ANDROID}>
    <data><variable name="label" type="String"/></data>
    <TextView android:layout_width="match_parent" android:layout_height="wrap_content" android:text="@{{label ?? `land`}}"/>
</layout>
""",
    "app/src/main/res/layout/simple.xml": f"""\
<?xml version="1.0" encoding="utf-8"?>
<FrameLayout {ANDROID} android:layout_width="match_parent" android:layout_height="match_parent">
    <TextView android:id="@+id/simple_text" android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="@string/save"/>
</FrameLayout>
""",
}

ROOT_XDL = f"""\
project {{
  name "binding"
  defaultVariant "debug"
  tools {{ kotlin "{KOTLIN}", androidBuildTools "36.0.0" }}

  defaults [
    Module {{ java 17 }},
    Android {{ compileSdk 36, minSdk 24 }},
  ]
}}
"""
MODULES = {
    "app": """\
androidApplication {
  applicationId "ex.app"
  versionCode 1
  versionName "1.0"
  namespace "ex.app"
  targetSdk 36
  buildTypes [release: { minify true, unsigned true }]
  viewBinding {}
  dataBinding {}
  dependencies { implementation [:projects.lib, :projects.plain] }
}
""",
    "lib": """\
androidLibrary {
  namespace "ex.lib"
  dataBinding {}
  dependencies { implementation [:projects.base] }
}
""",
    "base": """\
androidLibrary {
  namespace "ex.base"
  dataBinding {}
}
""",
    "plain": """\
androidLibrary {
  namespace "ex.plain"
  viewBinding {}
}
""",
}

ROOT_GRADLE = f"""\
buildscript {{
    repositories {{ google(); mavenCentral() }}
    dependencies {{
        classpath "com.android.tools.build:gradle:{AGP}"
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:{KOTLIN}"
    }}
}}
"""


def module_gradle(kind, name, features, more="", dependencies=""):
    return f"""\
plugins {{ id "com.android.{kind}" }}
android {{
    namespace "ex.{name}"
    compileSdk 36
    defaultConfig {{ minSdk 24{more} }}
    compileOptions {{ sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }}
    buildFeatures {{ {features} }}
}}
{dependencies}"""


GRADLE = {
    "settings.gradle": 'dependencyResolutionManagement { repositories { google(); mavenCentral() } }\n'
                       'rootProject.name = "binding"\ninclude ":app", ":lib", ":base", ":plain"\n',
    "build.gradle": ROOT_GRADLE,
    "gradle.properties": "org.gradle.jvmargs=-Xmx2g\n",
    "app/build.gradle": module_gradle("application", "app", "dataBinding = true; viewBinding = true",
                                      '; applicationId "ex.app"; targetSdk 36; versionCode 1; versionName "1.0"',
                                      'dependencies { implementation project(":lib"); implementation project(":plain") }\n'),
    "lib/build.gradle": module_gradle("library", "lib", "dataBinding = true", dependencies='dependencies { implementation project(":base") }\n'),
    "base/build.gradle": module_gradle("library", "base", "dataBinding = true"),
    "plain/build.gradle": module_gradle("library", "plain", "viewBinding = true"),
}


def find_tandoor():
    built = ENGINE / "target/debug/tandoor"
    found = shutil.which("tandoor") or (str(built) if built.is_file() else None)
    if not found:
        raise RuntimeError("tandoor binary not found on PATH or at engine/target/debug/tandoor")
    return found


def find_gradle(explicit):
    if explicit:
        return explicit.resolve()
    for cand in sorted((Path.home() / ".gradle/wrapper/dists").glob("gradle-9.9.4-*/**/bin/gradle")):
        if cand.is_file():
            return cand
    return None


def environment(**more):
    env = dict(os.environ)
    sdk = Path.home() / "Library/Android/sdk"
    if not env.get("ANDROID_HOME") and not env.get("ANDROID_SDK_ROOT") and sdk.is_dir():
        env["ANDROID_HOME"] = str(sdk)
    env.update(more)
    return env


def tandoor(root, command, *args, ok=True):
    result = subprocess.run([find_tandoor(), command, *args, "--once", "--json"], cwd=root, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=environment())
    assert result.stdout, (result.returncode, result.stderr)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == ok, (result.returncode, json.dumps(report, indent=1), result.stderr)
    return report


def ran(report):
    return {s["step"] for s in report["steps"]}


def write(root, files):
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def project(root):
    write(root, {**SOURCES, "tandoor.xdl": ROOT_XDL, **{f"{name}/tandoor.xdl": text for name, text in MODULES.items()}})


def files(root):
    root = Path(root)
    return {str(p.relative_to(root)): p.read_bytes() for p in sorted(root.rglob("*")) if p.is_file()}


def entries(archive):
    with ZipFile(archive) as z:
        return {n: z.read(n) for n in z.namelist() if not n.endswith("/")}


def dex(apk):
    return b"".join(data for name, data in entries(apk).items() if name.endswith(".dex"))


# What data binding leaves in a module's folder, and the classes made from it.
OUTPUTS = ["generated", "layouts", "binding-log", "binding-in/deps", "binding-out", "binding-classes", "apt-generated", "javac", "kotlin"]


def outputs(root, variant="debug"):
    found = {}
    for module in MODULES:
        for part in OUTPUTS:
            found.update({f"{module}/{part}/{name}": data for name, data in files(root / ".tandoor" / variant / module / part).items()})
    return found


def log(path):
    """A list of layouts with a class; Java writes it as UTF-16 with a mark for the order of its bytes."""
    return json.loads(path.read_bytes().decode("utf-16"))["mappings"]


class Parity:
    """Clean builds of copies of the project beside the incremental ones, which must give the same, byte for byte."""

    def __init__(self, directory):
        self.directory = Path(directory)
        self.pool = ThreadPoolExecutor(2)
        self.all = []

    def check(self, name, root, apk):
        copy = self.directory / f"clean-{len(self.all)}"
        shutil.copytree(root, copy, ignore=shutil.ignore_patterns(".tandoor"))
        self.all.append(self.pool.submit(self.build, name, copy, Path(apk).read_bytes(), outputs(root)))

    @staticmethod
    def build(name, copy, apk, before):
        clean = tandoor(copy, "build", ":app", "--locked", "--offline")
        after = outputs(copy)
        assert after.keys() == before.keys(), (name, sorted(after.keys() ^ before.keys()))
        assert after == before, (name, [k for k in after if after[k] != before[k]])
        assert Path(clean["apk"]).read_bytes() == apk, f"{name}: the APK is not that of a clean build"
        shutil.rmtree(copy)

    def finish(self):
        for one in self.all:
            one.result()
        self.pool.shutdown()


def replace(path, *pairs):
    text = path.read_text(encoding="utf-8")
    for old, new in pairs:
        assert text.count(old) == 1, (path, old, text.count(old))
        text = text.replace(old, new)
    path.write_text(text, encoding="utf-8")


def check_engine():
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve() / "binding"
        project(root)
        parity = Parity(directory)
        out = root / ".tandoor/debug"
        app, lib = root / "app/src/main", root / "lib/src/main"
        build = lambda ok=True: tandoor(root, "build", ":app", "--locked", "--offline", ok=ok)

        # A first build finds the libraries, the annotation processor among them.
        first = tandoor(root, "build", ":app")
        original = Path(first["apk"]).read_bytes()
        locked = (root / "tandoor.lock").read_text(encoding="utf-8")
        for name in ["databinding-common", "databinding-runtime", "databinding-adapters", "databinding-ktx", "databinding-compiler"]:
            assert f"androidx.databinding:{name}:{AGP}" in locked, name

        # Layouts lose data binding before aapt2 sees them, but no line.
        stripped = (out / "lib/layouts/res/0/layout/lib_card.xml").read_text(encoding="utf-8")
        assert "<layout" not in stripped and "@{" not in stripped and 'android:tag="layout/lib_card_0"' in stripped, stripped
        assert len(stripped.splitlines()) == len(SOURCES["lib/src/main/res/layout/lib_card.xml"].splitlines()), stripped
        assert not (out / "app/layouts/res/0/layout/simple.xml").exists(), "a layout without data binding stays as it is"
        assert 'filePath="lib/src/main/res/layout/lib_card.xml"' in (out / "lib/layouts/info/lib_card-layout.xml").read_text(encoding="utf-8")

        # The classes of layouts, from all modules; the application sees those of the others.
        mappings = log(out / "app/binding-log/ex.app-binding_classes.json")
        assert {k: v["qualified_name"] for k, v in mappings.items()} == {
            "activity_main": "ex.app.databinding.ActivityMainBinding", "lib_card": "ex.lib.databinding.LibCardBinding", "plain_row": "ex.plain.databinding.PlainRowBinding", "base_note": "ex.base.ui.NoteView",
            "row": "ex.app.databinding.RowBinding", "simple": "ex.app.databinding.SimpleBinding"}, mappings
        made = files(out / "app/apt-generated")
        assert {"ex/app/databinding/ActivityMainBindingImpl.java", "ex/app/databinding/RowBindingImpl.java", "ex/app/databinding/RowBindingLandImpl.java",
                "ex/app/BR.java", "ex/lib/BR.java", "ex/base/BR.java", "androidx/databinding/library/baseAdapters/BR.java", "ex/app/DataBinderMapperImpl.java",
                "androidx/databinding/DataBinderMapperImpl.java", "androidx/databinding/DataBindingComponent.java"} <= made.keys(), sorted(made)
        impl = made["ex/app/databinding/ActivityMainBindingImpl.java"].decode()
        assert "ex.lib.Adapters.badge(" in impl and "TextViewBindingAdapter.setText" in impl and "InverseBindingListener" in impl, impl

        # A layout of a library names the class R that has a resource, and the binding of a layout below it.
        impl = files(out / "lib/apt-generated")["ex/lib/databinding/LibCardBindingImpl.java"].decode()
        assert "ex.base.R.string.base_prefix" in impl and "ex.base.ui.NoteView" in impl and "ex.base.R.layout.base_note" in impl, impl

        # A library keeps for itself what each application makes with its own numbers.
        classes, kept = files(out / "lib/javac"), files(out / "lib/binding-classes")
        assert {"ex/lib/databinding/LibCardBinding.class", "ex/lib/databinding/LibCardBindingImpl.class", "ex/lib/DataBinderMapperImpl.class"} <= classes.keys(), sorted(classes)
        assert kept.keys() == {"ex/lib/BR.class", "ex/base/BR.class", "ex/lib/DataBindingTriggerClass.class", "androidx/databinding/DataBindingComponent.class", "androidx/databinding/library/baseAdapters/BR.class"}, sorted(kept)
        assert files(out / "lib/binding-out").keys() == {"ex.lib-br.bin", "ex.lib-setter_store.json"}
        code = dex(first["apk"])
        for name in [b"Lex/lib/databinding/LibCardBindingImpl;", b"Lex/lib/BR;", b"Landroidx/databinding/DataBinderMapperImpl;", b"Lex/app/databinding/RowBindingLandImpl;"]:
            assert name in code, name
        assert not ran(build()), "nothing changed, so nothing may run"
        parity.check("first build", root, first["apk"])

        # An expression in the library: its implementation changes, the class that others compile against does not.
        card = lib / "res/layout/lib_card.xml"
        replace(card, ("@{Labels.shout(user.name)}", "@{Labels.shout(user.name) + `?`}"))
        report = build()
        steps = ran(report)
        assert {":lib layouts", ":lib javac"} <= steps and ":app layouts" not in steps and ":app kotlin" not in steps, steps
        assert Path(report["apk"]).read_bytes() != original
        parity.check("expression", root, report["apk"])

        # A property in the library's Java: the numbers in BR change in the application, too, whose files did not.
        replace(lib / "java/ex/lib/User.java", ("    @Bindable public int getVisits()", "    @Bindable public boolean isAdmin() { return visits > 9; }\n    @Bindable public int getVisits()"))
        report = build()
        assert ":app javac" in ran(report), ran(report)
        assert b"admin" in (out / "app/apt-generated/ex/app/BR.java").read_bytes() and b"admin" in (out / "app/apt-generated/ex/lib/BR.java").read_bytes()
        parity.check("property", root, report["apk"])

        # A variable, in the library's layout and in the application's that hands it over.
        replace(card, ("""        <variable name="user" """, """        <variable name="loud" type="boolean"/>\n        <variable name="user" """), ("app:badge=\"@{user.name}\"", "app:badge=\"@{loud ? user.name : null}\""))
        replace(app / "res/layout/activity_main.xml", ("""app:user="@{user}"/>""", """app:user="@{user}" app:loud="@{user.admin}"/>"""))
        report = build()
        assert "setLoud(" in (out / "lib/generated/binding/ex/lib/databinding/LibCardBinding.java").read_text(encoding="utf-8")
        assert "setLoud(" in (out / "app/apt-generated/ex/app/databinding/ActivityMainBindingImpl.java").read_text(encoding="utf-8")
        parity.check("variable", root, report["apk"])

        # Only the name of a binding adapter's method: no class of the library that the application compiles against names it.
        replace(lib / "java/ex/lib/Adapters.java", ("public static void badge(", "public static void mark("))
        report = build()
        assert "ex.lib.Adapters.mark(" in (out / "app/apt-generated/ex/app/databinding/ActivityMainBindingImpl.java").read_text(encoding="utf-8")

        # Mistakes name the layout that somebody can change. What was there before comes back afterwards.
        good = card.read_text(encoding="utf-8")
        for bad, says in [(good.replace("user.visits", "user.guests"), "guests"), (good.replace("<TextView android:layout_width", "<TextView android:nonsense=\"1\" android:layout_width"), "nonsense")]:
            assert bad != good
            card.write_text(bad, encoding="utf-8")
            failure = json.dumps(build(ok=False))
            assert says in failure and "lib/src/main/res/layout/lib_card.xml" in failure and ".tandoor/debug/lib/layouts" not in failure, failure
        card.write_text(good, encoding="utf-8")
        again = build()
        assert Path(again["apk"]).read_bytes() == Path(report["apk"]).read_bytes()

        # A new layout, one that stops to have data binding, and one that goes away with its variant for wide screens.
        write(app, {"res/layout/extra.xml": SOURCES["app/src/main/res/layout/row.xml"].replace("label", "title")})
        write(app, {"res/layout/simple.xml": SOURCES["app/src/main/res/layout/simple.xml"].replace("FrameLayout", "LinearLayout")})
        (app / "res/layout-land/row.xml").unlink()
        report = build()
        made = files(out / "app/apt-generated")
        assert "ex/app/databinding/ExtraBindingImpl.java" in made and "ex/app/databinding/RowBindingLandImpl.java" not in made, sorted(made)
        assert "ex/app/databinding/RowBindingLandImpl.class" not in files(out / "app/javac")
        parity.check("layouts", root, report["apk"])

        # A module gets data binding, and loses it again.
        replace(root / "plain/tandoor.xdl", ("viewBinding {}", "viewBinding {}\n  dataBinding {}"))
        report = tandoor(root, "build", ":app")
        assert "Lex/plain/DataBinderMapperImpl;".encode() in dex(report["apk"])
        parity.check("feature on", root, report["apk"])
        write(root, {"plain/tandoor.xdl": MODULES["plain"], **{k: v for k, v in SOURCES.items() if not k.startswith("plain/")}})
        (app / "res/layout/extra.xml").unlink()
        last = tandoor(root, "build", ":app")
        assert Path(last["apk"]).read_bytes() == original, "with the first sources comes the first APK"
        left = {k for k in outputs(root) if k.startswith("plain/")}
        assert left == {"plain/generated/binding/ex/plain/databinding/PlainRowBinding.java", "plain/binding-log/ex.plain-binding_classes.json",
                        "plain/javac/ex/plain/databinding/PlainRowBinding.class", "plain/kotlin/ex/plain/Plain.class", "plain/kotlin/META-INF/plain.kotlin_module"}, sorted(left)
        parity.finish()
    print("Engine data binding checks passed (outputs, no-op, expression, property, variable, adapter, mistakes, layouts, feature on and off, clean parity)")


def check_release_and_aar():
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve() / "binding"
        project(root)
        release = tandoor(root, "build", ":app", "--variant", "release")
        code = dex(release["apk"])
        assert b"databinding" in code or b"DataBinderMapper" in code
        built = tandoor(root, "build", ":lib", "--variant", "debug")
        aar = next((root / ".tandoor/debug/lib").glob("*.aar"))
        content = entries(aar)
        assert {"data-binding/ex.lib-br.bin", "data-binding/ex.lib-setter_store.json", "data-binding-base-class-log/ex.lib-binding_classes.json"} <= content.keys(), sorted(content)
        assert b"<layout" not in content["res/layout/lib_card.xml"] and b"@{" not in content["res/layout/lib_card.xml"]
        with ZipFile(io.BytesIO(content["classes.jar"])) as jar:
            names = set(jar.namelist())
        assert "ex/lib/databinding/LibCardBindingImpl.class" in names and "ex/lib/BR.class" not in names and "ex/lib/DataBindingTriggerClass.class" not in names, names
        assert built["ok"]

        # An application that has only the published AAR gets the same classes from it as from the module.
        tandoor(root, "build", ":app")
        inside = files(root / ".tandoor/debug/app/apt-generated")
        other = Path(directory).resolve() / "outside"
        project(other)
        for name in ["lib", "base"]:
            shutil.rmtree(other / name)
        repository = Path(directory).resolve() / "repository"
        for name in ["base", "lib"]:
            replace(root / name / "tandoor.xdl", ("  dataBinding {}", '  dataBinding {}\n  publishing { group "ex.published", version "1.0" }'))
        for name in [":base", ":lib"]:
            tandoor(root, "publish", name, "--repo", str(repository))
        replace(other / "tandoor.xdl", ('defaultVariant "debug"', f'defaultVariant "debug"\n  repositories ["{repository.as_uri()}", :google, :mavenCentral]'))
        replace(other / "app/tandoor.xdl", (":projects.lib, ", '"ex.published:lib:1.0", '))
        tandoor(other, "build", ":app")
        outside = files(other / ".tandoor/debug/app/apt-generated")
        assert outside == inside, sorted(k for k in outside.keys() | inside.keys() if outside.get(k) != inside.get(k))
    print("Release, AAR content and AAR consumption checks passed")


def check_tests():
    unit = """\
package ex.lib;

import static org.junit.Assert.assertEquals;

import androidx.databinding.Observable;
import org.junit.Test;

public class UserTest {
    @Test public void tellsWhichPropertyChanged() {
        int[] seen = {0};
        User user = new User("Ada");
        user.addOnPropertyChangedCallback(new Observable.OnPropertyChangedCallback() {
            @Override public void onPropertyChanged(Observable sender, int property) { seen[0] = property; }
        });
        user.setName("Grace");
        assertEquals(BR.name, seen[0]);
    }
}
"""
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve() / "binding"
        project(root)
        write(root, {"lib/src/test/java/ex/lib/UserTest.java": unit, "lib/src/androidTest/java/ex/lib/CardTest.java": """\
package ex.lib;

import ex.lib.databinding.LibCardBinding;
import org.junit.Test;

public class CardTest {
    @Test public void inflates() { LibCardBinding.inflate(null).setUser(new User("Ada" + BR.name)); }
}
"""})
        tests = """
  testing { device { runner "androidx.test.runner.AndroidJUnitRunner" }%s }
  testDependencies {
    unit { implementation ["junit:junit:4.13.2"] }
    device { implementation ["junit:junit:4.13.2", "androidx.test:runner:1.6.2"] }
  }
}
"""
        xdl = MODULES["lib"].rstrip()[:-1]
        write(root, {"lib/tandoor.xdl": xdl + tests % ""})
        tandoor(root, "test", ":lib")
        assert not (root / ".tandoor/debug/lib@test/apt-generated").exists()
        # With resources, tests get a class BR and a mapper of their own, as with Android's plugin.
        write(root, {"lib/tandoor.xdl": xdl + tests % ", unit { includeAndroidResources true }"})
        tandoor(root, "test", ":lib")
        made = files(root / ".tandoor/debug/lib@test/apt-generated")
        assert {"androidx/databinding/DataBinderMapperImpl.java", "ex/lib/BR.java"} <= made.keys(), sorted(made)
        # The APK with the tests of a library is where its bindings run.
        device = tandoor(root, "device-test", ":lib", "--assemble-only")
        apks = list((root / ".tandoor/debug/lib@androidTest").glob("*.apk"))
        assert len(apks) == 1, (device, apks)
        code = dex(apks[0])
        for name in [b"Landroidx/databinding/DataBinderMapperImpl;", b"Lex/lib/BR;", b"Lex/lib/databinding/LibCardBindingImpl;", b"Lex/lib/CardTest;"]:
            assert name in code, name
    print("Library unit test and device test checks passed")


def kotlin_binding():
    sources = dict(SOURCES)
    sources.pop("lib/src/main/java/ex/lib/User.java")
    sources["lib/src/main/java/ex/lib/User.kt"] = """package ex.lib

import android.widget.TextView
import androidx.databinding.*

class User(name: String) : BaseObservable() {
    @get:Bindable var name = name
        set(value) { field = value; notifyPropertyChanged(BR.name) }
    @get:Bindable var visits = 0
        set(value) { field = value; notifyPropertyChanged(BR.visits) }
}

@BindingAdapter("kotlinBadge")
fun badge(view: TextView, text: String?) { view.contentDescription = text }
"""
    card = "lib/src/main/res/layout/lib_card.xml"
    sources[card] = sources[card].replace("app:badge=", "app:kotlinBadge=")
    sources["app/src/main/java/ex/app/Property.kt"] = "package ex.app\nfun property(): Int = BR.visits\n"
    return sources


def check_kapt():
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve() / "binding"
        modules = {f"{n}/tandoor.xdl": text.replace("dataBinding {}", "dataBinding {}\n  kotlin { kapt {} }")
                   if n in ("app", "lib") else text for n, text in MODULES.items()}
        write(root, {**kotlin_binding(), "tandoor.xdl": ROOT_XDL, **modules})
        first = tandoor(root, "build", ":app")
        out = root / ".tandoor/debug"
        assert {":lib kapt", ":app kapt"} <= ran(first)
        assert b"UserKt.badge" in (out / "lib/kapt/java/ex/lib/databinding/LibCardBindingImpl.java").read_bytes()
        warm = tandoor(root, "build", ":app", "--locked")
        assert not ran(warm), warm["steps"]
        tandoor(root, "build", ":lib")
        with ZipFile(io.BytesIO(entries(next((out / "lib").glob("*.aar")))["classes.jar"])) as jar:
            assert "ex/lib/BR.class" not in jar.namelist() and "ex/lib/User.class" in jar.namelist()
        user = root / "lib/src/main/java/ex/lib/User.kt"
        replace(user, ("@get:Bindable var visits", "@get:Bindable val admin = true\n    @get:Bindable var visits"))
        edited = tandoor(root, "build", ":app", "--locked")
        assert b"admin" in (out / "app/kapt/java/ex/app/BR.java").read_bytes()
        parity = Parity(directory)
        parity.check("Kotlin bindable", root, edited["apk"])
        parity.finish()
    print("Kotlin binding adapters, BR, AAR and incremental parity passed")


def gradle_outputs(root, module, kapt=False):
    """What AGP leaves for the same parts, by the names that Tandoor has for them."""
    build = root / module / "build"
    of = {
        "generated/binding": "generated/data_binding_base_class_source_out/debug/out",
        "generated/java": "generated/data_binding_trigger/debug",
        "layouts/info": "intermediates/data_binding_layout_info_type_package/debug/packageDebugResources/out",
        "binding-log": "intermediates/data_binding_base_class_log_artifact/debug/dataBindingGenBaseClassesDebug/out",
        "binding-in/deps": "intermediates/data_binding_dependency_artifacts/debug/dataBindingMergeDependencyArtifactsDebug",
        "binding-out": "intermediates/data_binding_artifact/debug/compileDebugJavaWithJavac",
        "apt-generated": "generated/ap_generated_sources/debug/out",
        "javac": "intermediates/javac/debug/compileDebugJavaWithJavac/classes",
    }
    if kapt:
        of["binding-out"] = "intermediates/data_binding_artifact/debug/kaptDebugKotlin"
        of["kapt/java"] = "generated/source/kapt/debug"
        of["kotlin"] = "intermediates/built_in_kotlinc/debug/compileDebugKotlin/classes" if kapt == "com.android.legacy-kapt" else "tmp/kotlin-classes/debug"
        del of["apt-generated"]
    # For view binding alone AGP makes some of them, too, but nothing reads them.
    parts = of if module != "plain" else ["generated/binding", "binding-log", "javac"]
    return {ours: files(build / of[ours]) for ours in parts}


def check_gradle_parity(gradle, plugin=None):
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve() / "binding"
        scripts = dict(GRADLE)
        if plugin:
            legacy = plugin == "com.android.legacy-kapt"
            if legacy:
                scripts["build.gradle"] = ROOT_GRADLE.replace("dependencies {", 'dependencies {\n        classpath "com.android.tools.build:gradle-kotlin:9.3.2"')
            else:
                scripts["gradle.properties"] += "android.builtInKotlin=false\nandroid.newDsl=false\n"
            for module in MODULES:
                file = module + "/build.gradle"
                ids = "" if legacy else '; id "org.jetbrains.kotlin.android"'
                if module in ("app", "lib"):
                    ids += f'; id "{plugin}"'
                scripts[file] = scripts[file].replace('" }', '"' + ids + ' }', 1)
                if not legacy:
                    scripts[file] += "\nkotlin { compilerOptions { jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17 } }\n"
        write(root, {**(kotlin_binding() if plugin else SOURCES), **scripts})
        init = ENGINE / "import/model.init.gradle"

        def run_gradle(model, *tasks):
            subprocess.run([str(gradle), "tandoorModel", *tasks, "-q", "--no-daemon", "--no-configuration-cache", "-I", str(init)], cwd=root, check=True,
                           env=environment(TANDOOR_MODEL=str(model), TANDOOR_VARIANT="debug"))

        def run_import(model, *args):
            return subprocess.run([find_tandoor(), "import", "--model", str(model), "--variant", "debug", *args], cwd=root, env=environment(), text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)

        run_gradle(root / "model.json", "assembleDebug")
        # No gap, and none accepted.
        imported = run_import(root / "model.json")
        assert imported.returncode == 0, imported.stdout
        assert "every class path has the same libraries, versions, files and order" in imported.stdout, imported.stdout
        said = {name: (root / name / "tandoor.xdl").read_text(encoding="utf-8") for name in MODULES}
        for name, text in said.items():
            assert ("dataBinding {}" in text) == (name != "plain") and "databinding" not in text and "annotationProcessor" not in text, text

        built = tandoor(root, "build", ":app", "--locked")
        for module in MODULES:
            for part, want in gradle_outputs(root, module, plugin if module in ("app", "lib") else None).items():
                have = files(root / ".tandoor/debug" / module / part)
                if part == "javac":
                    # AGP takes the classes that a library hides out of its JAR, Tandoor out of this folder.
                    have.update(files(root / ".tandoor/debug" / module / "binding-classes"))
                if part == "binding-log":
                    want, have = ({k: json.loads(v.decode("utf-16")) for k, v in x.items()} for x in (want, have))
                assert want.keys() == have.keys() and want, (module, part, sorted(want.keys() ^ have.keys()))
                assert want == have, (module, part, [k for k in want if want[k] != have[k]])
        with ZipFile(root / "app/build/outputs/apk/debug/app-debug.apk") as theirs, ZipFile(built["apk"]) as ours:
            assert theirs.read("resources.arsc") == ours.read("resources.arsc")

        if plugin:
            print(f"Gradle {gradle} {plugin} import (0 gaps) and output parity passed")
            return

        # What Tandoor does not do is refused, and settings of the feature come over.
        gradle_text = GRADLE["app/build.gradle"]
        write(root, {"app/build.gradle": gradle_text + "android.dataBinding.enableForTests = true\n", "lib/build.gradle": GRADLE["lib/build.gradle"] + "android.dataBinding.addKtx = false\n"})
        for path in [*root.rglob("tandoor.xdl"), root / "tandoor.lock"]:
            path.unlink()
        run_gradle(root / "other.json")
        refused = run_import(root / "other.json")
        assert refused.returncode != 0 and "enableForTests is not supported" in refused.stdout, refused.stdout
        accepted = run_import(root / "other.json", "--accept-gaps")
        assert accepted.returncode == 0, accepted.stdout
        assert re.search(r"dataBinding \{ addKtx false \}", (root / "lib/tandoor.xdl").read_text(encoding="utf-8")), (root / "lib/tandoor.xdl").read_text(encoding="utf-8")
    print(f"Gradle {gradle} import (0 gaps) and output parity checks passed")


CHECKS = {"engine": check_engine, "kapt": check_kapt, "release": check_release_and_aar, "tests": check_tests}

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle", type=Path, help="Optional path to a Gradle executable for the AGP parity checks")
    parser.add_argument("--only", action="append", choices=[*CHECKS, "gradle"], help="Run only these checks (repeatable)")
    args = parser.parse_args()
    for name, check in CHECKS.items():
        if not args.only or name in args.only:
            check()
    if not args.only or "gradle" in args.only:
        gradle = find_gradle(args.gradle)
        if gradle:
            for plugin in (None, "com.android.legacy-kapt", "org.jetbrains.kotlin.kapt"):
                check_gradle_parity(gradle, plugin)
        else:
            print("Skipping the Gradle parity checks (no Gradle 9.9.4 found; use --gradle)")
