"""Compare partially quoted Android values in app sources and an AAR with AGP 9.5.3.

Run with JDK 21, Android platform and build tools 36 and GRADLE pointing to
the Gradle 9.9.4 executable. Pass --offline if the tools are already cached.
"""
import argparse
from difflib import unified_diff
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aidl_apt import sha256, tandoor, tandoor_bin

VALUES = r'''<resources>
  <string name="PREFIX_message"><![CDATA[See <a href="url">link</a><br>
]]></string>
  <string name="PREFIX_two">  before "middle" after   </string>
  <string name="PREFIX_left">  before &quot;tail&quot;  </string>
  <string name="PREFIX_right">  "head" after  </string>
  <string name="PREFIX_plain"> before   after </string>
  <string name="PREFIX_escaped"> before \"middle\" after </string>
  <string name="PREFIX_full">  "  text   "  </string>
  <string name="PREFIX_styled"> <b>before "middle" after</b>  </string>
  <item type="string" name="PREFIX_item"> before "middle" after </item>
  <string-array name="PREFIX_array"><item> before "middle" after </item></string-array>
  <plurals name="PREFIX_count"><item quantity="other"> before "middle" after </item></plurals>
</resources>
'''


def write(path, text):
    path.parent.mkdir(exist_ok=True, parents=True)
    path.write_text(text)


def prepare(root):
    repo = root / "repo"
    lib = repo / "org/example/text/1/text-1"
    write(lib.with_suffix(".pom"), """<project><modelVersion>4.0.0</modelVersion>
<groupId>org.example</groupId><artifactId>text</artifactId><version>1</version><packaging>aar</packaging></project>""")
    with ZipFile(lib.with_suffix(".aar"), "w") as archive:
        archive.writestr("AndroidManifest.xml", '<manifest package="example.text"/>')
        archive.writestr("res/values/values.xml", VALUES.replace("PREFIX", "lib"))
        archive.writestr("res/values-fr/values.xml", '<resources><string name="lib_message"> "a" b </string></resources>')
        archive.writestr("res/raw/other.txt", "unchanged")
        archive.writestr("R.txt", "".join(f"int string lib_{n} 0x0\n" for n in
                         ("message", "two", "left", "right", "plain", "escaped", "full", "styled", "item"))
                         + "int array lib_array 0x0\nint plurals lib_count 0x0\nint raw other 0x0\n")
    write(root / "settings.gradle", """dependencyResolutionManagement {
    repositories { maven { url = uri('repo') }; google(); mavenCentral() }
}
rootProject.name = 'quoted'
include ':app'
""")
    write(root / "gradle.properties", "org.gradle.jvmargs=-Xmx1g -XX:ActiveProcessorCount=2\n")
    app = root / "app"
    write(app / "build.gradle", """buildscript {
    repositories { google(); mavenCentral(); gradlePluginPortal() }
    dependencies { classpath 'com.android.tools.build:gradle:9.5.3' }
}
apply plugin: 'com.android.application'
android {
    namespace 'example.quoted'
    compileSdk 36
    defaultConfig { minSdk 24; targetSdk 36; versionCode 1; versionName '1' }
}
dependencies { implementation 'org.example:text:1' }
""")
    write(app / "src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root / "tandoor.xdl", f"""project {{
 name "quoted"
 defaultVariant "debug"
 repositories [{{ url "{repo.as_uri()}" }}, :google, :mavenCentral]
 tools {{ kotlin "2.3.0", androidPlugin "9.5.3", androidBuildTools "36.0.0" }}
}}
""")
    write(app / "tandoor.xdl", """androidApplication {
 namespace "example.quoted"
 applicationId "example.quoted"
 compileSdk 36
 minSdk 24
 targetSdk 36
 versionCode 1
 versionName "1"
 buildTypes [debug: {}]
 dependencies { implementation ["org.example:text:1"] }
}
""")
    # A second, unchanged file in the same folder must survive edits to the first.
    write(app / "src/main/res/values/strings.xml", VALUES.replace("PREFIX", "app"))
    return app / "src/main/res/values/edit.xml"


def check(root, flags):
    aapt = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0/aapt2"

    def decoded(path):
        return subprocess.check_output([aapt, "dump", "resources", path], text=True).splitlines(keepends=True)

    def build(*, noop=False, **env):
        result = tandoor(root, "build", ":app", "--locked", "--once", *flags, env=dict(TANDOOR_CACHE="off", **env))
        assert result["signed"]
        if noop:
            assert not result["steps"], result["steps"]
        apk = root / result["apk"]
        assert sorted(p.name for p in (apk.parent / "res").rglob("*.flat")) == [
            "values_edit.arsc.flat", "values_strings.arsc.flat"]
        return apk

    source = prepare(root)
    original = '<resources><string name="edit"> before "middle" after </string></resources>'
    write(source, original)
    subprocess.run([tandoor_bin(), "lock", ":app", *flags], cwd=root, check=True)
    digests = []
    compiled = []
    for text in (original, original.replace('"middle"', 'middle'), original):
        source.write_text(text)
        subprocess.run([os.environ.get("GRADLE", "gradle"), "--no-daemon", "--max-workers=2",
                        *flags, ":app:processDebugResources"], cwd=root, check=True)
        linked, = (root / "app/build/intermediates/linked_resources_binary_format").rglob("*.ap_")
        apk = build()
        before, after = decoded(linked), decoded(apk)
        assert before == after, "".join(unified_diff(before, after, "Gradle", "Tandoor"))
        digests.append(sha256(apk))
        compiled.append({p.name: sha256(p) for p in (apk.parent / "res").rglob("*.flat")})
        assert sha256(build(noop=True)) == digests[-1]
        assert source.read_text() == text
        assert any("string/lib_message" in line for line in before)
        with ZipFile(apk) as zip_file:
            assert zip_file.read("res/raw/other.txt") == b"unchanged"
        # Use independent compiled resources, including the AAR, on every replay.
        with TemporaryDirectory(dir=root.parent) as tmp:
            store = Path(tmp) / "store"
            store.mkdir()
            files = Path(os.environ.get("TANDOOR_STORE", Path.home() / ".cache/tandoor")) / "files"
            (store / "files").symlink_to(files, target_is_directory=True)
            clean = build(TANDOOR_OUT=str(Path(tmp) / "out"), TANDOOR_STORE=str(store))
            assert sha256(apk) == sha256(clean)
            archive, = (store / "resources").glob("*/res.zip")
            with ZipFile(archive) as z:
                assert sorted(z.namelist()) == ["raw_other.txt.flat", "values-fr_values.arsc.flat", "values_values.arsc.flat"]
        print("Matched Gradle resources and clean signed APK", sha256(apk), flush=True)

    assert digests[0] == digests[2] != digests[1], digests
    assert compiled[0] == compiled[2]
    assert [name for name in compiled[0] if compiled[0][name] != compiled[1][name]] == ["values_edit.arsc.flat"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true")
    with TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), ["--offline"] if parser.parse_args().offline else [])
