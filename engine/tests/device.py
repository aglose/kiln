"""Build and compare instrumented test APKs. Pass --device SERIAL to also run AndroidJUnitRunner."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET


def run(*args, success=True):
    result = subprocess.run(["kiln", "device-test", "--once", "--json", *args], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


def digest(apk):
    return hashlib.sha256(apk.read_bytes()).digest()


def check_results(result, expected):
    """Check that CI consumers get the same cases and status as the command."""
    counts = {status: list(expected.values()).count(status) for status in ("passed", "failed", "skipped")}
    assert {k: result[k] for k in counts} == counts, result
    suite = ET.parse(result["xml"]).getroot()
    assert suite.tag == "testsuite" and int(suite.get("tests")) == len(expected)
    assert int(suite.get("failures")) == counts["failed"] and int(suite.get("skipped")) == counts["skipped"]
    cases = suite.findall("testcase")
    assert len(cases) == len(expected)
    actual = {}
    for case in cases:
        assert case.find("error") is None
        name = case.get("classname") + "#" + case.get("name")
        actual[name] = ("failed" if case.find("failure") is not None else
                        "skipped" if case.find("skipped") is not None else "passed")
    assert actual == expected, actual
    assert [f["class"] + "#" + f["name"] for f in result["failures"]] == [
        name for name, status in expected.items() if status == "failed"]
    print("AndroidJUnitRunner", counts, flush=True)
    return suite


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--device")
parser.add_argument("--expect-avd", help="Check the emulator name before installing the APKs")
parser.add_argument("--expect-api", type=int, help="Check the Android API level before installing the APKs")
args = parser.parse_args()
device = args.device
if args.expect_avd is not None or args.expect_api is not None:
    if not device:
        parser.error("--expect-avd and --expect-api require --device")
    adb = [Path(os.environ["ANDROID_HOME"]) / "platform-tools/adb", "-s", device]
    if args.expect_avd is not None:
        name = subprocess.check_output([*adb, "emu", "avd", "name"], text=True, timeout=15).splitlines()
        if not name or name[0] != args.expect_avd:
            parser.error(f"{device} should be AVD {args.expect_avd}, got {name!r}")
    if args.expect_api is not None:
        api = subprocess.check_output([*adb, "shell", "getprop", "ro.build.version.sdk"], text=True, timeout=15).strip()
        if api != str(args.expect_api):
            parser.error(f"{device} should run API {args.expect_api}, got {api!r}")
        print(f"Verified {device} running Android API {api}", flush=True)

with TemporaryDirectory() as directory:
    root = Path(directory) / "app & library"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".kiln"))
    app = root / "app"
    build = app / "kiln.xdl"
    build.write_text(build.read_text().replace("androidApplication {", """androidApplication {
  testing { device { runner "androidx.test.runner.AndroidJUnitRunner", animationsDisabled true,
    applicationId "kiln.example.checks", namespace "kiln.example.testing",
    runnerArguments [message: "it's a test"] } }
  testDependencies { device { implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] } }"""))
    source = app / "src/androidTest/kotlin/kiln/example/DeviceTest.kt"
    source.parent.mkdir(parents=True)
    source.write_text("""package kiln.example
import org.junit.Test
import org.junit.Ignore
import org.junit.Assert.assertEquals
import androidx.test.platform.app.InstrumentationRegistry
class DeviceTest {
    @Test fun target() {
        assertEquals("it's a test", InstrumentationRegistry.getArguments().getString("message"))
        assertEquals("kiln.example.checks", InstrumentationRegistry.getInstrumentation().context.packageName)
        val c = InstrumentationRegistry.getInstrumentation().targetContext
        assertEquals("kiln.example", c.packageName)
        assertEquals("Kiln example", c.getString(R.string.app_name))
        assertEquals("kiln.example.MainActivity", MainActivity::class.java.name)
    }
    @Test @Ignore fun skip() {}
}
""")
    extra = app / "src/androidTestDebug/java/kiln/example/ExtraTest.java"
    extra.parent.mkdir(parents=True)
    extra.write_text("""package kiln.example;
public class ExtraTest {
    @org.junit.Test public void failure() { org.junit.Assert.fail("debug <&>"); }
}
""")
    lock = root / "kiln.lock"
    original = lock.read_bytes()
    run("--locked", "--assemble-only", success=False)
    assert original == lock.read_bytes()
    report = run("--assemble-only")
    apk, tests = map(Path, (report["apk"], report["testApk"]))
    before = digest(apk), digest(tests)
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    subprocess.run([tools / "apksigner", "verify", tests], check=True)
    manifest = ET.parse(tests.parent / "AndroidManifest.xml")
    android = "{http://schemas.android.com/apk/res/android}"
    assert manifest.getroot().get("package") == "kiln.example.checks"
    assert manifest.find("instrumentation").get(android + "targetPackage") == "kiln.example"
    assert manifest.find("application").get(android + "testOnly") == "true"
    subprocess.run(["kiln", "lock", "--offline"], cwd=root, check=True)
    locked = ["--offline", "--locked"]
    if device:
        options = [*locked, "--device", device]
        target = "kiln.example.DeviceTest#target"
        skip = "kiln.example.DeviceTest#skip"
        result = run(*options, success=False)
        suite = check_results(result, {target: "passed", skip: "skipped", "kiln.example.ExtraTest#failure": "failed"})
        assert "debug <&>" in suite.find("testcase/failure").text
        assert "debug <&>" in result["failures"][0]["trace"]
        check_results(run(*options, "--only", target), {target: "passed"})
    extra.unlink()
    run(*locked, "--assemble-only")
    after = digest(apk), digest(tests)
    assert before[0] == after[0] and before[1] != after[1]
    shutil.rmtree(root / ".kiln")
    run(*locked, "--assemble-only")
    assert (digest(apk), digest(tests)) == after
    if device:
        check_results(run(*options), {target: "passed", skip: "skipped"})
