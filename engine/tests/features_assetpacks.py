"""End-to-end verification of dynamic features and asset packs in app bundles, and of their import from Gradle.

Needs `tandoor` on PATH, ANDROID_HOME, a JDK 21 and bundletool's class path (looked up in Gradle's cache, or --bundletool JAR...).
    python3 features_assetpacks.py                  what Tandoor builds: contents, edits, clean builds, APKs, refusals
    python3 features_assetpacks.py --gradle PATH    in addition `tandoor import`, and a comparison with the bundles of this Gradle
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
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

ANDROID = "http://schemas.android.com/apk/res/android"
DIST = "http://schemas.android.com/apk/distribution"
KOTLIN = "2.3.20"
PLUGIN = "9.3.2"

# An app, two dynamic features, a library that both sides use and one that only a feature uses, and two asset packs.
SOURCES = {
    "app/src/main/AndroidManifest.xml": f"""<manifest xmlns:android="{ANDROID}">
  <application android:label="@string/app_name"><activity android:name=".Main" android:exported="true"/></application>
</manifest>
""",
    "app/src/main/kotlin/org/example/split/Main.kt": """package org.example.split
open class Main : android.app.Activity() {
  override fun onCreate(b: android.os.Bundle?) { super.onCreate(b); title = org.example.shared.Greeting().text(this) }
}
class PublicBase { fun value() = 1 }
""",
    "app/src/main/res/values/values.xml": """<resources>
  <string name="app_name">Split</string>
  <string name="title_extras">Extras</string>
</resources>
""",
    "app/src/main/assets/base.txt": "base\n",
    "app/rules.pro": "-keep class org.example.split.PublicBase { *; }\n",
    "extras/src/main/AndroidManifest.xml": f"""<manifest xmlns:android="{ANDROID}" xmlns:dist="{DIST}">
  <dist:module dist:instant="false" dist:title="@string/title_extras">
    <dist:delivery><dist:on-demand/></dist:delivery>
    <dist:fusing dist:include="true"/>
  </dist:module>
  <application><activity android:name=".ExtrasActivity" android:label="@string/title_extras" android:exported="false"/></application>
</manifest>
""",
    "extras/src/main/kotlin/org/example/extras/ExtrasActivity.kt": """package org.example.extras
class ExtrasActivity : org.example.split.Main() {
  override fun onCreate(b: android.os.Bundle?) {
    super.onCreate(b); setContentView(R.layout.extras)
    title = org.example.only.Only().text(this) + getString(org.example.split.R.string.app_name) + org.example.split.PublicBase().value() + JavaPart.id(this)
  }
}
""",
    "extras/src/main/java/org/example/extras/JavaPart.java": """package org.example.extras;
public class JavaPart { public static String id(android.content.Context c) { return c.getString(R.string.extras_label) + BuildConfig.APPLICATION_ID; } }
""",
    "extras/src/main/res/layout/extras.xml": f"""<TextView xmlns:android="{ANDROID}" android:id="@+id/extras_text"
  android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="@string/extras_label"/>
""",
    "extras/src/main/res/values/values.xml": """<resources>
  <string name="extras_label">Label</string>
</resources>
""",
    "extras/src/main/assets/extras.txt": "extras\n",
    "extras/src/main/resources/extras.properties": "a=1\n",
    "extras/extras.pro": "-keep class org.example.extras.JavaPart { *; }\n",
    "extras/src/test/kotlin/org/example/extras/ExtrasTest.kt": """package org.example.extras
class ExtrasTest {
  @org.junit.Test fun usesTheApp() {
    org.junit.Assert.assertEquals(1, org.example.split.PublicBase().value())
    org.junit.Assert.assertEquals("org.example.split", BuildConfig.APPLICATION_ID)
  }
}
""",
    "maps/src/main/AndroidManifest.xml": f"""<manifest xmlns:android="{ANDROID}" xmlns:dist="{DIST}">
  <dist:module dist:instant="false" dist:title="@string/app_name">
    <dist:delivery><dist:install-time/></dist:delivery>
    <dist:fusing dist:include="true"/>
  </dist:module>
  <application><activity android:name=".MapActivity" android:exported="false"/></application>
</manifest>
""",
    "maps/src/main/kotlin/org/example/maps/MapActivity.kt": """package org.example.maps
class MapActivity : android.app.Activity() { override fun onCreate(b: android.os.Bundle?) { super.onCreate(b); title = getString(R.string.map) } }
""",
    "maps/src/main/res/values/values.xml": '<resources><string name="map">Map</string></resources>\n',
    "shared/src/main/kotlin/org/example/shared/Greeting.kt": """package org.example.shared
class Greeting { fun text(c: android.content.Context): String = c.getString(R.string.greeting) }
""",
    "shared/src/main/res/values/values.xml": '<resources><string name="greeting">Hi</string></resources>\n',
    "only/src/main/AndroidManifest.xml": f"""<manifest xmlns:android="{ANDROID}"><uses-permission android:name="android.permission.VIBRATE"/></manifest>
""",
    "only/src/main/kotlin/org/example/only/Only.kt": """package org.example.only
class Only { fun text(c: android.content.Context): String = c.getString(R.string.only) + org.example.shared.Greeting().text(c) }
""",
    "only/src/main/res/values/values.xml": '<resources><string name="only">Only</string></resources>\n',
    "only/src/main/assets/only.txt": "only\n",
    "startpack/src/main/assets/start/a.txt": "start\n",
    "levels/src/main/assets/levels/one.txt": "one\n",
    "levels/src/main/assets/levels/.hidden": "hidden\n",
}

TANDOOR = {
    "tandoor.xdl": f"""project {{
  name "split-example"
  tools {{ kotlin "{KOTLIN}" }}
  defaults [Module {{ java 17 }}, Android {{ compileSdk 36, minSdk 24 }}]
}}
""",
    "app/tandoor.xdl": """androidApplication {
  applicationId "org.example.split"
  versionCode 3
  versionName "1.3"
  targetSdk 36
  namespace "org.example.split"
  dynamicFeatures [:projects.extras, :projects.maps]
  assetPacks [:projects.startpack, :projects.levels]
  buildTypes [release: { minify true, keepRules [:androidOptimize, "rules.pro"], signing :debug }]
  dependencies { implementation [:projects.shared] }
}
""",
    "extras/tandoor.xdl": """dynamicFeature {
  namespace "org.example.extras"
  buildConfig [:]
  buildTypes [release: { keepRules ["extras.pro"] }]
  dependencies { implementation [:projects.app, :projects.only, "androidx.startup:startup-runtime:1.2.0"] }
  testDependencies { unit { implementation ["junit:junit:4.13.2"] } }
}
""",
    "maps/tandoor.xdl": """dynamicFeature {
  namespace "org.example.maps"
  dependencies { implementation [:projects.app] }
}
""",
    "shared/tandoor.xdl": 'androidLibrary { namespace "org.example.shared" }\n',
    "only/tandoor.xdl": """androidLibrary {
  namespace "org.example.only"
  dependencies { api [:projects.shared] }
}
""",
    "startpack/tandoor.xdl": 'assetPack {\n  packName "startpack"\n  deliveryType "install-time"\n}\n',
    "levels/tandoor.xdl": 'assetPack {\n  packName "levels"\n  deliveryType "on-demand"\n}\n',
}


def gradle_files():
    def android(name, plugin, more="", deps=""):
        return f"""plugins {{ id "{plugin}" }}
android {{
  namespace "org.example.{name}"
  compileSdk 36
  defaultConfig {{ minSdk 24 }}
  compileOptions {{ sourceCompatibility 17; targetCompatibility 17 }}
  {more}
}}
dependencies {{ {deps} }}
"""
    pack = 'plugins {{ id "com.android.asset-pack" }}\nassetPack {{ packName = "{}"; dynamicDelivery {{ deliveryType = "{}" }} }}\n'
    plugins = "\n".join(f'  id "com.android.{p}" version "{PLUGIN}" apply false' for p in ("application", "library", "dynamic-feature", "asset-pack"))
    return {
        "settings.gradle": """pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "split-example"
include ":app", ":extras", ":maps", ":shared", ":only", ":startpack", ":levels"
""",
        "gradle.properties": "android.useAndroidX=true\norg.gradle.jvmargs=-Xmx2g\n",
        "build.gradle": f"""buildscript {{
  repositories {{ google(); mavenCentral() }}
  dependencies {{ classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:{KOTLIN}" }}
}}
plugins {{
{plugins}
}}
""",
        "app/build.gradle": android("split", "com.android.application", """defaultConfig { applicationId "org.example.split"; targetSdk 36; versionCode 3; versionName "1.3" }
  buildTypes { release { minifyEnabled true; proguardFiles getDefaultProguardFile("proguard-android-optimize.txt"), "rules.pro" } }
  dynamicFeatures = [":extras", ":maps"]
  assetPacks = [":startpack", ":levels"]""", 'implementation project(":shared")'),
        "extras/build.gradle": android("extras", "com.android.dynamic-feature", """buildFeatures { buildConfig = true }
  buildTypes { release { proguardFiles "extras.pro" } }""",
            'implementation project(":app"); implementation project(":only"); implementation "androidx.startup:startup-runtime:1.2.0"; testImplementation "junit:junit:4.13.2"'),
        "maps/build.gradle": android("maps", "com.android.dynamic-feature", "", 'implementation project(":app")'),
        "shared/build.gradle": android("shared", "com.android.library"),
        "only/build.gradle": android("only", "com.android.library", "", 'api project(":shared")'),
        "startpack/build.gradle": pack.format("startpack", "install-time"),
        "levels/build.gradle": pack.format("levels", "on-demand"),
    }


def write(root, files):
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def tandoor(root, *args, env=None, ok=True):
    result = subprocess.run(["tandoor", *args, "--once", "--json"], cwd=root, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    assert result.stdout, result.stderr
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == ok, (result.returncode, json.dumps(report)[:6000], result.stderr)
    return report


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def steps(report):
    return [s["step"] for s in report["steps"]]


# Protocol buffers, as far as a manifest needs them.
def fields(data):
    def number(i):
        value = shift = 0
        while True:
            value |= (data[i] & 127) << shift
            shift += 7
            i += 1
            if data[i - 1] < 128:
                return value, i
    i = 0
    while i < len(data):
        tag, i = number(i)
        if tag & 7 == 0:
            value, i = number(i)
        elif tag & 7 == 2:
            size, i = number(i)
            value, i = data[i:i + size], i + size
        else:
            size = {1: 8, 5: 4}[tag & 7]
            value, i = data[i:i + size], i + size
        yield tag >> 3, value


def element(node):
    """The first element of an XmlNode: its name, attributes and children."""
    body = next(v for n, v in fields(node) if n == 1)
    name, attributes, children = "", {}, []
    for number, value in fields(body):
        if number == 3:
            name = value.decode()
        elif number == 4:
            a = dict((n, v) for n, v in fields(value) if n in (1, 2, 3))
            attributes[(a.get(1, b"").decode(), a[2].decode())] = a.get(3, b"").decode()
        elif number == 5 and any(n == 1 for n, _ in fields(value)):
            children.append(element(value))
    return name, attributes, children


def below(node, *names):
    found = [node]
    for name in names:
        found = [c for f in found for c in f[2] if c[0] == name]
    return found


def package_ids(table):
    """Package id by package name, from resources.pb."""
    packages = [dict(fields(v)) for n, v in fields(table) if n == 2]
    return {p[2].decode(): next(v for _, v in fields(p[1])) for p in packages}


def classes(archive, module):
    """The classes defined in the dex files of a module."""
    tool = max(Path(os.environ["ANDROID_HOME"], "build-tools").glob("*/dexdump"), key=lambda p: [int(x) for x in re.findall(r"\d+", p.parent.name)])
    found = []
    with TemporaryDirectory() as directory:
        for name in archive.namelist():
            if name.startswith(f"{module}/dex/"):
                file = Path(archive.extract(name, directory))
                text = subprocess.run([tool, file], stdout=subprocess.PIPE, check=True).stdout.decode("utf-8", "replace")
                found += re.findall(r"Class descriptor  : 'L(.*);'", text)
    assert len(found) == len(set(found)), f"a class is twice in {module}"
    return set(found)


def bundletool_path(given):
    if given:
        return given
    cache = Path(os.environ.get("GRADLE_USER_HOME", Path.home() / ".gradle"), "caches/modules-2/files-2.1")

    def newest(group, name):
        jars = [j for j in cache.glob(f"{group}/{name}/*/*/*.jar") if not j.name.endswith("-sources.jar") and "android" not in j.parent.parent.name]
        return max(jars, key=lambda j: [int(x) for x in re.findall(r"\d+", j.parent.parent.name)], default=None)
    wanted = [("com.android.tools.build", "bundletool"), ("com.google.guava", "guava"), ("com.google.guava", "failureaccess"),
              ("com.google.protobuf", "protobuf-java"), ("com.google.protobuf", "protobuf-java-util"), ("com.google.dagger", "dagger"),
              ("javax.inject", "javax.inject"), ("jakarta.inject", "jakarta.inject-api"), ("com.android.tools.build", "aapt2-proto"),
              ("com.android.tools.build", "apksig"), ("com.android.tools", "common"), ("com.android.tools.build", "apkzlib"),
              ("com.google.code.gson", "gson"), ("org.slf4j", "slf4j-api"), ("org.bitbucket.b_c", "jose4j")]
    jars = [newest(*w) for w in wanted]
    assert jars[0], f"no bundletool in {cache}: build a bundle with Gradle once, or pass --bundletool"
    return [str(j) for j in jars if j]


def bundletool(jars, *args):
    java = str(Path(os.environ["JAVA_HOME"], "bin/java")) if "JAVA_HOME" in os.environ else "java"
    result = subprocess.run([java, "-cp", os.pathsep.join(jars), "com.android.tools.build.bundletool.BundleToolMain", *args],
                            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    assert result.returncode == 0, result.stdout + result.stderr
    return result.stdout


def check_bundle(file, minified):
    with ZipFile(file) as z:
        names = z.namelist()
        assert len(names) == len(set(names)), "duplicate entries"
        assert {n.split("/")[0] for n in names} - {"META-INF", "BUNDLE-METADATA", "BundleConfig.pb"} == {"base", "extras", "maps", "startpack", "levels"}
        assert {n for n in names if n.startswith("levels/")} == {"levels/assets.pb", "levels/manifest/AndroidManifest.xml", "levels/assets/levels/one.txt", "levels/assets/levels/.hidden"}
        assert {n for n in names if n.startswith("startpack/")} == {"startpack/assets.pb", "startpack/manifest/AndroidManifest.xml", "startpack/assets/start/a.txt"}
        for name in ("base/assets/base.txt", "extras/assets/extras.txt", "extras/assets/only.txt", "extras/res/layout/extras.xml",
                     "extras/root/extras.properties", "extras/resources.pb", "maps/resources.pb"):
            assert name in names, name
        assert "base/assets/only.txt" not in names and "base/res/layout/extras.xml" not in names
        # A number for the resources of each feature, by its place in the list.
        assert package_ids(z.read("base/resources.pb")) == {"org.example.split": 0x7f}
        assert package_ids(z.read("extras/resources.pb")) == {"org.example.split.extras": 0x7e}
        assert package_ids(z.read("maps/resources.pb")) == {"org.example.split.maps": 0x7d}

        manifest = lambda module: element(z.read(f"{module}/manifest/AndroidManifest.xml"))
        for module, delivery in (("startpack", "install-time"), ("levels", "on-demand")):
            root = manifest(module)
            assert root[1][("", "package")] == "org.example.split" and root[1][("", "split")] == module, root
            (part,) = below(root, "module")
            assert part[1][(DIST, "type")] == "asset-pack" and [d[0] for d in below(part, "delivery")[0][2]] == [delivery], part
        for module, delivery in (("extras", "on-demand"), ("maps", "install-time")):
            root = manifest(module)
            assert root[1][("", "package")] == "org.example.split" and root[1][("", "split")] == module, root
            assert root[1][(ANDROID, "versionCode")] == "3", root
            assert [d[0] for d in below(root, "module", "delivery")[0][2]] == [delivery]
        # The app knows the components of its features, and says where they are.
        activities = {a[1][(ANDROID, "name")]: a[1].get((ANDROID, "splitName")) for a in below(manifest("base"), "application", "activity")}
        assert activities == {"org.example.split.Main": None, "org.example.extras.ExtrasActivity": "extras", "org.example.maps.MapActivity": "maps"}, activities
        assert [p[1][(ANDROID, "name")] for p in below(manifest("base"), "uses-permission")] == ["android.permission.VIBRATE"]

        base, extras, maps = (classes(z, m) for m in ("base", "extras", "maps"))
        assert not base & extras and not base & maps and not extras & maps, "a class is in two parts"
        assert {"org/example/split/Main", "org/example/split/PublicBase"} <= base
        assert {"org/example/extras/ExtrasActivity", "org/example/extras/JavaPart"} <= extras
        assert "org/example/maps/MapActivity" in maps
        if not minified:
            assert {"org/example/shared/Greeting", "org/example/shared/R$string", "kotlin/Unit"} <= base
            assert {"org/example/only/Only", "org/example/only/R$string", "org/example/extras/R$layout", "androidx/startup/AppInitializer"} <= extras
            assert not any(c.startswith(("org/example/split/", "kotlin/", "org/example/shared/")) for c in extras | maps)


class Project:
    """A copy of the project in a folder of its own."""

    def __init__(self, directory, variants):
        self.directory, self.root, self.cleaned = Path(directory), Path(directory) / "split", 0
        write(self.root, {**SOURCES, **TANDOOR})
        for variant in variants:
            subprocess.run(["tandoor", "lock", "--variant", variant], cwd=self.root, check=True, stdout=subprocess.DEVNULL)

    def build(self, *args, ok=True, env=None):
        return tandoor(self.root, "build", "--locked", "--offline", *args, ok=ok, env=env)

    def same_as_clean(self, bundle, *args):
        """What an edit gives must be what a build from nothing gives."""
        self.cleaned += 1
        out = self.directory / f"clean-{self.cleaned}"
        clean = self.build("--bundle", *args, env=dict(os.environ, TANDOOR_OUT=str(out)))
        file = self.root / clean["bundle"]
        assert file.resolve().is_relative_to(out.resolve()), file
        assert digest(file) == digest(bundle), f"the clean build differs: {bundle} {file}"
        shutil.rmtree(out)


def check_edits(variant, jars):
    with TemporaryDirectory() as directory:
        project = Project(directory, [variant])
        root, build, same_as_clean = project.root, project.build, project.same_as_clean
        flags = ("--variant", variant)
        minified = variant == "release"
        bundle = root / build("--bundle", *flags)["bundle"]
        assert bundle.suffix == ".aab"
        check_bundle(bundle, minified)
        said = bundletool(jars, "validate", f"--bundle={bundle}")
        assert "Feature module: extras" in said and "Asset pack: levels" in said, said
        first = digest(bundle)
        same_as_clean(bundle, *flags)
        again = build("--bundle", *flags)
        assert not again["steps"] and digest(bundle) == first, steps(again)

        def edit(name, change, check=lambda ran, z: None):
            file = root / name
            old = file.read_bytes() if file.exists() else None
            write(root, {name: change(old.decode() if old else "")})
            ran = steps(build("--bundle", *flags))
            assert ran and digest(bundle) != first, name
            with ZipFile(bundle) as z:
                check(ran, z)
            same_as_clean(bundle, *flags)
            if old is None:
                file.unlink()
            else:
                file.write_bytes(old)
            build("--bundle", *flags)
            assert digest(bundle) == first, f"undoing the edit of {name} gives another bundle"

        def pack_edit(ran, z):
            assert ran == [":app bundle"], ran
            assert z.read("levels/assets/levels/one.txt") == b"two\n"
        edit("levels/src/main/assets/levels/one.txt", lambda t: "two\n", pack_edit)
        edit("startpack/src/main/assets/start/new.txt", lambda t: "new\n", lambda ran, z: z.getinfo("startpack/assets/start/new.txt"))

        def feature_edit(ran, z):
            # Without R8, code of a feature concerns nothing but that feature.
            if not minified:
                assert ran and all(s.startswith(":extras ") or s == ":app bundle" for s in ran), ran
        edit("extras/src/main/kotlin/org/example/extras/ExtrasActivity.kt", lambda t: t.replace("getString(org", '"!" + getString(org'), feature_edit)
        edit("extras/src/main/res/values/values.xml", lambda t: t.replace("<resources>", '<resources><string name="another">Another</string>'))
        # A resource that moves the numbers of the app, which the features use.
        edit("app/src/main/res/values/values.xml", lambda t: t.replace("<resources>", '<resources><string name="aaa">First</string>'))

        def manifest_edit(ran, z):
            permissions = {p[1][(ANDROID, "name")] for p in below(element(z.read("base/manifest/AndroidManifest.xml")), "uses-permission")}
            assert permissions == {"android.permission.VIBRATE", "android.permission.INTERNET"}, permissions
        edit("maps/src/main/AndroidManifest.xml", lambda t: t.replace("<application>", '<uses-permission android:name="android.permission.INTERNET"/><application>'), manifest_edit)
        if not minified:
            edit("app/src/main/kotlin/org/example/split/Main.kt", lambda t: t.replace("fun value() = 1", "fun value() = 1.5"))
    print(f"Engine checks of the {variant} bundle passed (contents, manifests, bundletool, edits, {project.cleaned} clean builds byte for byte)")


def check_rules():
    with TemporaryDirectory() as directory:
        project = Project(directory, ["debug", "release"])
        root, build, same_as_clean = project.root, project.build, project.same_as_clean
        tests = tandoor(root, "test", ":extras", "--offline")
        assert tests["passed"] == 1 and not tests["failures"], tests

        # The delivery type and the order of the features come from the build files.
        def with_files(files, *args, ok=True):
            old = {name: (root / name).read_text(encoding="utf-8") for name in files}
            write(root, {name: old[name].replace(*change) if isinstance(change, tuple) else change for name, change in files.items()})
            assert all((root / name).read_text(encoding="utf-8") != old[name] for name in files), files
            try:
                return tandoor(root, "build", "--offline", *args, ok=ok)
            finally:
                write(root, old)
        report = with_files({"levels/tandoor.xdl": ("on-demand", "fast-follow")}, "--bundle")
        with ZipFile(root / report["bundle"]) as z:
            assert [d[0] for d in below(element(z.read("levels/manifest/AndroidManifest.xml")), "module", "delivery")[0][2]] == ["fast-follow"]
        report = with_files({"app/tandoor.xdl": (":projects.extras, :projects.maps", ":projects.maps, :projects.extras")}, "--bundle")
        with ZipFile(root / report["bundle"]) as z:
            assert package_ids(z.read("maps/resources.pb")) == {"org.example.split.maps": 0x7e}
        report = with_files({"tandoor.xdl": ("minSdk 24", "minSdk 26")}, "--bundle")
        with ZipFile(root / report["bundle"]) as z:
            assert package_ids(z.read("extras/resources.pb")) == {"org.example.split.extras": 0x80}
            assert package_ids(z.read("maps/resources.pb")) == {"org.example.split.maps": 0x81}

        # An APK cannot have dynamic features. It has the packs that come with the app.
        said = json.dumps(build(ok=False))
        assert ":extras, :maps" in said and "tandoor build --bundle" in said, said
        no_features = ("  dynamicFeatures [:projects.extras, :projects.maps]\n", "")
        unused = {name: (root / name).read_text(encoding="utf-8") for name in ("extras/tandoor.xdl", "maps/tandoor.xdl")}
        for name in unused:
            (root / name).unlink()
        report = with_files({"app/tandoor.xdl": no_features})
        with ZipFile(root / report["apk"]) as z:
            assert z.read("assets/start/a.txt") == b"start\n" and "assets/levels/one.txt" not in z.namelist()
        assert any(":levels (on-demand)" in w["message"] for w in report["warnings"]), report["warnings"]
        write(root, {"startpack/src/main/assets/base.txt": "twice\n"})
        said = json.dumps(with_files({"app/tandoor.xdl": no_features}, ok=False))
        assert "assets/base.txt is in :app and in :startpack" in said, said
        (root / "startpack/src/main/assets/base.txt").unlink()
        write(root, unused)

        # What does not work together is said before anything is built.
        for change, words in (
            ({"app/tandoor.xdl": ("minify true", "minify true, shrinkResources true")}, "shrinkResources does not work together with dynamic features"),
            ({"extras/tandoor.xdl": ('keepRules ["extras.pro"]', 'keepRules ["extras.pro"], minify true')}, "minify"),
            ({"maps/tandoor.xdl": ("[:projects.app]", "[:projects.app, :projects.only]")}, "both bring :only"),
            ({"maps/tandoor.xdl": ("[:projects.app]", "[:projects.app, :projects.extras]")}, "does not support one that depends on another"),
            ({"levels/tandoor.xdl": ('"levels"', '"maps"')}, "would both be 'maps' in the bundle"),
        ):
            said = json.dumps(with_files(change, "--bundle", "--variant", "release", ok=False))
            assert words in said, (words, said)
        bundle = root / tandoor(root, "build", "--offline", "--bundle")["bundle"]
        same_as_clean(bundle)
    print("Engine checks of the rest passed (unit tests, delivery, resource numbers, APKs, refusals)")


def check_engine(jars):
    # Each has its own project, so they can run side by side.
    with ThreadPoolExecutor() as pool:
        for done in [pool.submit(check_edits, "debug", jars), pool.submit(check_edits, "release", jars), pool.submit(check_rules)]:
            done.result()


def check_gradle(gradle):
    """`tandoor import` must have nothing to say, and both must build the same bundle."""
    with TemporaryDirectory() as directory:
        root = Path(directory) / "split"
        write(root, {**SOURCES, **gradle_files()})
        env = dict(os.environ, PATH=os.pathsep.join([str(Path(gradle).resolve().parent), os.environ["PATH"]]))
        result = subprocess.run([gradle, "-q", "bundleDebug", "bundleRelease"], cwd=root, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        assert result.returncode == 0, result.stdout
        for variant in ("debug", "release"):
            result = subprocess.run(["tandoor", "import", "--variant", variant], cwd=root, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            assert result.returncode == 0, result.stdout
            assert "Tandoor takes the same as Gradle" in result.stdout and "Worth a look" not in result.stdout, result.stdout
            app = (root / "app/tandoor.xdl").read_text(encoding="utf-8")
            assert "dynamicFeatures [:projects.extras, :projects.maps]" in app and "assetPacks [:projects.startpack, :projects.levels]" in app, app
            assert (root / "extras/tandoor.xdl").read_text(encoding="utf-8").startswith("dynamicFeature {")
            assert (root / "levels/tandoor.xdl").read_text(encoding="utf-8") == TANDOOR["levels/tandoor.xdl"]
            ours = tandoor(root, "build", "--bundle", "--variant", variant, "--locked", "--offline", env=dict(env, TANDOOR_STRICT_IMPORT="1"))["bundle"]
            with ZipFile(root / ours) as a, ZipFile(root / f"app/build/outputs/bundle/{variant}/app-{variant}.aab") as b:
                # Debug builds put the classes into other dex files, and only Tandoor lists the libraries of one.
                skip = ("META-INF/", "BUNDLE-METADATA/") if variant == "release" else ("META-INF/", "BUNDLE-METADATA/", "base/dex/", "extras/dex/", "maps/dex/")
                names = [{n for n in z.namelist() if not n.startswith(skip)} for z in (a, b)]
                assert names[0] == names[1], names[0] ^ names[1]
                same = [n for n in names[0] if n.startswith(("startpack/", "levels/")) or re.search(r"/(assets|root|dex)/", n) or n.endswith("/assets.pb")]
                differ = [n for n in same if a.read(n) != b.read(n) and not n.endswith("app-metadata.properties")]
                assert len(same) > 10 and not differ, differ
                for module in ("base", "extras", "maps"):
                    name = f"{module}/manifest/AndroidManifest.xml"
                    assert element(a.read(name)) == element(b.read(name)), name
                    assert package_ids(a.read(f"{module}/resources.pb")) == package_ids(b.read(f"{module}/resources.pb")), module
                    if module != "base":
                        plain = lambda z: {c for c in classes(z, module) if "$$ExternalSynthetic" not in c}
                        assert plain(a) == plain(b), (module, plain(a) ^ plain(b))
        # Build files that say something else are not taken for Gradle's.
        for name, old, new, words in (
            ("app/tandoor.xdl", ":projects.extras, :projects.maps", ":projects.maps, :projects.extras", "dynamicFeatures"),
            ("levels/tandoor.xdl", "on-demand", "fast-follow", "deliveryType"),
        ):
            text = (root / name).read_text(encoding="utf-8")
            write(root, {name: text.replace(old, new)})
            result = subprocess.run(["tandoor", "import", "--variant", "release", "--model", ".tandoor/gradle.json"], cwd=root, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            assert result.returncode != 0 and words in result.stdout, result.stdout
            write(root, {name: text})
    print("Gradle checks passed (import of both variants without a gap, and with one for a wrong build file; the same entries, manifests, classes and packs)")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--gradle", metavar="PATH", help="also import a Gradle project with this Gradle, and compare the bundles")
    parser.add_argument("--only-gradle", action="store_true", help="with --gradle: leave out the checks of the engine")
    parser.add_argument("--bundletool", metavar="JAR", nargs="+", help="bundletool and its libraries (default: from Gradle's cache)")
    args = parser.parse_args()
    if not args.only_gradle:
        check_engine(bundletool_path(args.bundletool))
    if args.gradle:
        check_gradle(args.gradle)


if __name__ == "__main__":
    main()
