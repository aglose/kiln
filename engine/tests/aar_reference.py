"""Independent AGP 9.3.3 reference for a resource accessed from an AAR."""
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZipFile
import subprocess
import os
import xml.etree.ElementTree as ET
import json

assert os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
wrapper = Path("source/gradlew").resolve()
with TemporaryDirectory() as folder:
    root = Path(folder)
    (root / "settings.gradle").write_text("""
pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "lookup"
include ":app"
""")
    app = root / "app"
    res = app / "src/main/res/values"
    res.mkdir(parents=True)
    (app / "build.gradle").write_text("""
plugins {
    id "com.android.application" version "9.3.3"
    id "com.google.gms.google-services" version "4.5.0"
}
android {
    namespace "keep.app"
    compileSdk 36
    defaultConfig {
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1"
    }
    lint { xmlReport = true; htmlReport = false }
}
dependencies { implementation files("lookup.aar") }
""")
    (app / "src/main/AndroidManifest.xml").write_text("<manifest><application/></manifest>")
    def write(path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    write(app / "google-services.json", json.dumps({
        "project_info": {"project_number": "1", "project_id": "probe"},
        "client": [{"client_info": {"mobilesdk_app_id": "1:1:android:abcd",
                                    "android_client_info": {"package_name": "keep.app"}},
                    "api_key": [{"current_key": "test"}]}],
    }))
    write(app / "src/main/java/keep/app/Main.java", "package keep.app; public class Main {}\n")
    write(app / "src/main/res/values/lookup.xml", """<resources>
  <string name="dynamic_lookup">Read by name</string>
  <string name="unused_control">Never read</string>
</resources>""")
    with ZipFile(app / "lookup.aar", "w") as aar:
        aar.writestr("AndroidManifest.xml", '<manifest package="example.lookup"/>')
        aar.writestr("R.txt", "int raw lookup 0x7f010001\nint raw authored 0x7f010002\n")
        aar.writestr("res/raw/lookup.xml",
                     '<resources xmlns:tools="http://schemas.android.com/tools" tools:keep="@string/project_id,@string/optional"/>')
        aar.writestr("res/raw/authored.xml",
                     '<resources xmlns:tools="http://schemas.android.com/tools" tools:keep="@string/dynamic_lookup"/>')
    for overlay in [False, True]:
        if overlay:
            path = app / "src/debug/res/raw/lookup.txt"
            path.parent.mkdir(parents=True)
            path.write_text("The app replaces the AAR file.")
        subprocess.run([wrapper, "--no-daemon", "--max-workers=2", "--no-build-cache", ":app:lintDebug"], cwd=root, check=True)
        xml = ET.parse(app / "build/reports/lint-results-debug.xml")
        unused = [i.get("message") for i in xml.findall("issue[@id='UnusedResources']")]
        print("AGP overlay", overlay, "unused", unused)
        assert any("R.string.unused_control" in m for m in unused)
        assert any("R.string.dynamic_lookup" in m for m in unused)
        print("AGP generated project_id warning", any("R.string.project_id" in m for m in unused))
