"""Check the locked AndroidX pair and optionally run on a disposable emulator."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def tandoor(*args, success=True):
    result = subprocess.run(["tandoor", *args, "--once", "--json"], cwd=root,
                            text=True, stdout=subprocess.PIPE, timeout=300)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


def reject(message, *args):
    report = tandoor(*args, success=False)
    assert any(message in error["message"] for error in report["errors"]), report


def hashes(report):
    return [hashlib.sha256(Path(report[key]).read_bytes()).digest() for key in ("apk", "testApk")]


def check_cases(report, expected):
    assert report["orchestrator"] is True
    suite = ET.parse(report["xml"]).getroot()
    assert int(suite.get("tests")) == len(expected)
    cases = {}
    for case in suite.findall("testcase"):
        assert case.get("classname") == "tandoor.c2.IsolationTest"
        cases[case.get("name")] = ("failed" if case.find("failure") is not None else
                                   "skipped" if case.find("skipped") is not None else "passed")
    assert cases == expected, (cases, report)
    for status in ("passed", "skipped", "failed"):
        assert report[status] == list(expected.values()).count(status), report


def check_gradle(gradle):
    from kapt import write

    os.environ["PATH"] = str(gradle.parent) + os.pathsep + os.environ["PATH"]
    write(root, "settings.gradle", '''dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "orchestrator"
include ":app"
''')
    write(root, "build.gradle", '''buildscript {
    repositories { google(); mavenCentral() }
    dependencies {
        classpath "com.android.tools.build:gradle:9.3.2"
        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.0"
    }
}
''')
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, "app/src/androidTest/java/Example.java", "class Example {}")
    script = write(root, "app/build.gradle", '''plugins { id "com.android.application" }
android {
    namespace "tandoor.c2"
    compileSdk 36
    defaultConfig {
        applicationId "tandoor.c2"
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1.0"
        testInstrumentationRunner "androidx.test.runner.AndroidJUnitRunner"
    }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
    testOptions { execution "ANDROIDX_TEST_ORCHESTRATOR" }
}
dependencies {
    androidTestImplementation "androidx.test:runner:1.6.2"
    androidTestImplementation "androidx.test.ext:junit:1.2.1"
    androidTestUtil "androidx.test:orchestrator:1.5.0"
}
''')
    original = script.read_text()
    imported = tandoor("import")
    assert imported["gaps"] == imported["order"] == imported["advice"] == [], imported
    config = root / "app/tandoor.xdl"
    assert "orchestrator true" in config.read_text()
    model = root / ".tandoor/gradle.json"
    for check in [("--gradle", "--offline"), ("--model", str(model))]:
        assert not tandoor("check", *check)["order"]
    automatic = tandoor("device-test", ":app", "--assemble-only", "--locked")
    assert automatic["orchestrator"] and len(automatic["helperApks"]) == 2
    data = json.loads(model.read_text())
    tests = next(m for m in data["modules"] if m["path"] == ":app")["android"]["tests"]
    assert tests["execution"] == "ANDROIDX_TEST_ORCHESTRATOR"
    helper = next(apk for apk in tests["helperApks"] if apk["lib"].startswith("androidx.test:orchestrator:"))
    helper["lib"] = "androidx.test:orchestrator:1.4.2"
    drift = write(root, "drift.json", json.dumps(data))
    reject("verified", "check", "--model", str(drift))
    helper["lib"] = "androidx.test:orchestrator:1.5.0"
    tests["helperApks"][0]["sha256"] = "0" * 64
    drift.write_text(json.dumps(data))
    reject("verified", "check", "--model", str(drift))
    script.write_text(original.replace("ANDROIDX_TEST_ORCHESTRATOR", "ANDROID_TEST_ORCHESTRATOR"))
    reject("testOptions.execution", "check", "--gradle", "--offline")
    config.unlink()
    (root / "tandoor.xdl").unlink()
    reject("testOptions.execution", "import", "--offline")
    script.write_text(original)
    for file in (config, root / "tandoor.xdl"):
        file.unlink(missing_ok=True)
    release = tandoor("import", "--variant", "release")
    assert release["gaps"] == release["order"] == [], release
    print("Verified Gradle Orchestrator import, automatic assembly and unsupported execution refusal", flush=True)


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--gradle", type=Path, help="also verify import with this Gradle executable")
parser.add_argument("--device")
parser.add_argument("--expect-avd")
parser.add_argument("--expect-api", type=int)
args = parser.parse_args()
if args.device:
    adb = [Path(os.environ["ANDROID_HOME"]) / "platform-tools/adb", "-s", args.device]
    avd = subprocess.check_output([*adb, "emu", "avd", "name"], text=True, timeout=15).splitlines()
    if not avd or (args.expect_avd and avd[0] != args.expect_avd):
        parser.error(f"unexpected emulator {avd!r}")
    api = subprocess.check_output([*adb, "shell", "getprop", "ro.build.version.sdk"], text=True, timeout=15).strip()
    if args.expect_api and str(args.expect_api) != api:
        parser.error(f"unexpected device API {api}")
elif args.expect_avd or args.expect_api:
    parser.error("--expect-avd and --expect-api require --device")

if args.gradle:
    with TemporaryDirectory() as directory:
        root = Path(directory)
        check_gradle(args.gradle.resolve())

with TemporaryDirectory() as directory:
    root = Path(directory)
    example = Path(__file__).resolve().parents[1] / "example"
    shutil.copyfile(example / "tandoor.xdl", root / "tandoor.xdl")
    shutil.copytree(example / "gradle", root / "gradle")
    app = root / "app"
    main = app / "src/main/java/tandoor/c2"
    main.mkdir(parents=True)
    (main / "App.java").write_text("package tandoor.c2; public class App {}")
    (app / "src/main/AndroidManifest.xml").write_text(
        '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:label="C2"/></manifest>')
    source = app / "src/androidTest/java/tandoor/c2/IsolationTest.java"
    source.parent.mkdir(parents=True)
    source.write_text("""package tandoor.c2;
import org.junit.*;
import androidx.test.platform.app.InstrumentationRegistry;
public class IsolationTest {
    private static boolean seen;
    @Before public void fresh() {
        Assert.assertFalse("same process", seen);
        seen = true;
        Assert.assertEquals("hello", InstrumentationRegistry.getArguments().getString("marker"));
    }
    @Test public void first() {}
    @Test public void second() {}
    @Test @Ignore public void skip() {}
    @Test public void fail() { Assert.fail("expected <&>"); }
}
""")
    config = app / "tandoor.xdl"
    declaration = 'helpers ["androidx.test:orchestrator:1.5.0"]'
    project = f"""androidApplication {{
  namespace "tandoor.c2"
  applicationId "tandoor.c2"
  versionCode 1
  versionName "1.0"
  targetSdk 36
  testing {{ device {{
    runner "androidx.test.runner.AndroidJUnitRunner"
    {declaration}
    runnerArguments [marker: "hello"]
  }} }}
  testDependencies {{ device {{ implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] }} }}
}}
"""
    command = ["device-test", ":app", "--orchestrator"]
    locked = [*command, "--locked", "--offline"]
    config.write_text(project.replace(declaration, ""))
    reject("--orchestrator is for device-test", "build", "--orchestrator")
    reject("requires exactly one", *command, "--assemble-only")
    config.write_text(project.replace("orchestrator:1.5.0", "orchestrator:1.4.2"))
    reject("requires androidx.test:orchestrator:1.5.0", *command, "--assemble-only")
    config.write_text(project.replace("marker:", "isolated:"))
    reject("runner argument isolated", *command, "--assemble-only")
    config.write_text(project)
    reject("Android Test Orchestrator", "device-test", ":app", "--assemble-only")
    reject("does not fit", *locked, "--assemble-only")
    built = tandoor(*command, "--assemble-only")
    assert built["orchestrator"] is True
    assert sorted(Path(path).name for path in built["helperApks"]) == [
        "orchestrator-1.5.0.apk", "test-services-1.5.0.apk"], built
    lock = root / "tandoor.lock"
    original = lock.read_text()
    services = "androidx.test.services:test-services:1.5.0"
    assert f"\n{services}\n" in original
    lock.write_text(original.replace(f"\n{services}\n", "\n"))
    reject("locked helpers", *locked, "--assemble-only")
    lock.write_text(original)
    before = hashes(built)
    source.write_text(source.read_text().replace("expected <&>", "intentional <&>"))
    after = hashes(tandoor(*locked, "--assemble-only"))
    assert before[0] == after[0] and before[1] != after[1]
    shutil.rmtree(root / ".tandoor")
    assert hashes(tandoor(*locked, "--assemble-only")) == after
    assert lock.read_text() == original
    print("Verified Orchestrator helper lock, refusals and clean APK parity", flush=True)

    if not args.device:
        # AGP 9.6 uses standalone R8. Force fresh dexing with the new tool lock.
        tools = root / "tandoor.xdl"
        tools.write_text(tools.read_text().replace("tools {", 'tools { androidPlugin "9.6.0-alpha08",'))
        shutil.rmtree(root / ".tandoor")
        config.write_text(project.replace("orchestrator:1.5.0", "orchestrator:1.6.1"))
        newer = tandoor(*command, "--assemble-only")
        assert sorted(Path(path).name for path in newer["helperApks"]) == [
            "orchestrator-1.6.1.apk", "test-services-1.6.0.apk"], newer
        expected = hashes(newer)
        shutil.rmtree(root / ".tandoor")
        assert hashes(tandoor(*locked, "--assemble-only")) == expected
        print("Verified Orchestrator 1.6.1 and test-services 1.6.0 offline", flush=True)

    if args.device:
        run = [*locked, "--device", args.device]
        full = tandoor(*run, success=False)
        check_cases(full, dict(first="passed", second="passed", fail="failed", skip="skipped"))
        assert "intentional <&>" in full["failures"][0]["trace"], full
        check_cases(tandoor(*run, "--only", "tandoor.c2.IsolationTest#first"), dict(first="passed"))
        print(f"Verified process isolation, failure, ignore and selection on {avd[0]} API {api}")
