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


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--device")
device = parser.parse_args().device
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
        result = run(*options, success=False)
        assert [result[k] for k in ("passed", "failed", "skipped")] == [1, 1, 1], result
        assert "debug <&>" in ET.parse(result["xml"]).find("testcase/failure").text
        result = run(*options, "--only", "kiln.example.DeviceTest#target")
        assert result["passed"] == 1 and result["skipped"] == 0, result
    extra.unlink()
    run(*locked, "--assemble-only")
    after = digest(apk), digest(tests)
    assert before[0] == after[0] and before[1] != after[1]
    shutil.rmtree(root / ".kiln")
    run(*locked, "--assemble-only")
    assert (digest(apk), digest(tests)) == after
    if device:
        result = run(*options)
        assert result["passed"] == result["skipped"] == 1, result
        assert ET.parse(result["xml"]).find("testcase/skipped") is not None
