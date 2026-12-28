"""Check Licensee's generated Android asset, lock safety and Gradle task inspection."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aidl_apt import tandoor, sha256


def check(root, gradle, offline):
    (root / "settings.gradle").write_text("""\
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "licensecheck"
include ":app"
""")
    (root / "build.gradle").write_text("""\
buildscript {
    repositories { google(); mavenCentral() }
    dependencies {
        classpath "com.android.tools.build:gradle:9.3.2"
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.0"
        classpath "app.cash.licensee:licensee-gradle-plugin:1.14.1"
    }
}
""")
    app = root / "app"
    (app / "src/main").mkdir(parents=True)
    (app / "src/main/AndroidManifest.xml").write_text("<manifest><application/></manifest>")
    script = app / "build.gradle"
    original = """\
plugins {
    id "com.android.application"
    id "app.cash.licensee"
}
android {
    namespace "org.example.licensecheck"
    compileSdk 36
    defaultConfig {
        applicationId "org.example.licensecheck"
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1.0"
    }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
}
dependencies { implementation "org.jetbrains:annotations:13.0" }
licensee {
    allow("Apache-2.0")
    bundleAndroidAsset = true
}
"""
    script.write_text(original)
    args = ["--offline"] if offline else []
    env = dict(os.environ, PATH=str(gradle.parent) + os.pathsep + os.environ["PATH"])
    subprocess.run([gradle, *args, "-q", ":app:copyDebugLicenseeReportToAssets"], cwd=root, check=True)
    name = "app/cash/licensee/artifacts.json"
    reference = (app / "build/reports/licensee/androidDebug/artifacts.json").read_bytes()
    assert reference == (app / "build/generated/assets/copyDebugLicenseeReportToAssets" / name).read_bytes()
    shutil.rmtree(app / "build")
    imp = tandoor(root, "import", "--variant", "debug", *args, env=env)
    assert not imp["gaps"] and any(note.startswith("Licensee ") for note in imp["advice"])
    assert not (app / "build/reports/licensee").exists()
    assert f'licenseeAsset "{name}"' in (app / "tandoor.xdl").read_text()
    build = ("build", "--locked", "--once", "--offline")
    apk = root / tandoor(root, *build)["apk"]
    with ZipFile(apk) as archive:
        assert archive.read("assets/" + name) == reference
    assert not tandoor(root, *build)["steps"]
    clean = tandoor(root, *build, env=dict(env, TANDOOR_OUT=str(root / "clean")))
    assert sha256(apk) == sha256(root / clean["apk"])

    lock = root / "tandoor.lock"
    valid = lock.read_text()
    assert "[licensee :app debug]" in valid
    lock.write_text(valid.replace("Apache-2.0", "changed"))
    assert "Licensee" in str(tandoor(root, *build, ok=False))
    lock.write_text(valid)
    script.write_text(original + "\n// Changed Gradle inputs\n")
    assert "Gradle inputs for Licensee changed" in str(tandoor(root, *build, ok=False))
    script.write_text(original)
    assert "Licensee" in str(tandoor(root, "lock", "--offline", ok=False))
    assert lock.read_text() == valid

    def refused(*args):
        errors = tandoor(root, "import", "--offline", *args, env=env, ok=False)["errors"]
        for item in ["LicenseePlugin", "copyDebugLicenseeReportToAssets wired to", "licenseeAndroidDebug wired to"]:
            assert item in str(errors), errors

    model = (root / ".tandoor/gradle.json").read_text()
    modified = root / "modified.json"
    for field in ["plugin", "copy", "sha256", "asset"]:
        snapshot = json.loads(model)
        module = next(m for m in snapshot["modules"] if m["path"] == ":app")
        module["licensee"][field] = "different"
        modified.write_text(json.dumps(snapshot))
        refused("--model", str(modified))

    for bad in [
        original.replace('allow("Apache-2.0")', ''),
        original + '\ntasks.configureEach { if (name == "copyDebugLicenseeReportToAssets") doLast { throw new Error() } }',
        original + '\ntasks.configureEach { if (name == "licenseeAndroidDebug") onlyIf { false } }',
    ]:
        script.write_text(bad)
        refused("--variant", "debug")
    print("Licensee asset matches Gradle, warm and clean builds agree, unsafe changes refused")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    with TemporaryDirectory() as directory:
        check(Path(directory).resolve(), args.gradle_home.resolve() / "bin/gradle", args.offline)
