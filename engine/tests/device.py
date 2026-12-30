"""Build and compare instrumented test APKs. Pass --device SERIAL to also run AndroidJUnitRunner."""
import argparse
import hashlib
import http.server
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import threading
import xml.etree.ElementTree as ET

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def run(*args, success=True):
    result = subprocess.run(["tandoor", "device-test", "--once", "--json", *args], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    assert result.stdout.strip(), f"tandoor exited {result.returncode} with empty stdout"
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


def debug_keystore():
    prefs = Path(os.environ.get("ANDROID_PREFS_ROOT") or os.environ.get("ANDROID_SDK_HOME") or Path.home())
    home = Path(os.environ.get("ANDROID_USER_HOME") or prefs / ".android")
    keystore = home / "debug.keystore"
    if not keystore.is_file():
        home.mkdir(parents=True, exist_ok=True)
        subprocess.run([
            "keytool", "-genkeypair", "-keystore", keystore, "-storepass", "android",
            "-keypass", "android", "-alias", "androiddebugkey",
            "-dname", "CN=Android Debug,O=Android,C=US",
            "-keyalg", "RSA", "-keysize", "2048", "-validity", "10000",
        ], check=True)
    return keystore


def digest(apk):
    return hashlib.sha256(apk.read_bytes()).digest()


def reject(message, *args):
    report = run(*args, success=False)
    assert any(message in e["message"] for e in report["errors"]), report


def helper(name):
    """Make a test-only APK with a fresh label so stale installs cannot pass."""
    manifest = root / "AndroidManifest.xml"
    manifest.write_text(f"""<manifest xmlns:android="http://schemas.android.com/apk/res/android"
        package="tandoor.example.helper.{name}" android:versionCode="1">
        <application android:hasCode="false" android:testOnly="true" android:label="{root.parent.name}"/>
    </manifest>""")
    unsigned, signed = root / f"unsigned {name}.apk", root / f"helper {name}.apk"
    subprocess.run([tools / "aapt2", "link", "--manifest", manifest, "--min-sdk-version", "24",
                    "--target-sdk-version", "36", "-I", tools.parents[1] / "platforms/android-36/android.jar",
                    "-o", unsigned], check=True)
    subprocess.run([tools / "apksigner", "sign", "--ks", debug_keystore(), "--ks-pass", "pass:android",
                    "--ks-key-alias", "androiddebugkey", "--out", signed, unsigned], check=True)
    return signed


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


def check_helpers_library_and_standalone(directory, tools, device):
    """Exercise Maven/project helpers, library androidTest, and standalone com.android.test."""
    android = "{http://schemas.android.com/apk/res/android}"
    proj = Path(directory) / "extended"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", proj,
                    ignore=shutil.ignore_patterns(".tandoor"))
    label = proj.parent.name

    def run_in(*args, success=True):
        result = subprocess.run(["tandoor", "device-test", "--once", "--json", *args], cwd=proj,
                                stdout=subprocess.PIPE, text=True)
        assert result.stdout.strip(), f"tandoor exited {result.returncode} with empty stdout"
        report = json.loads(result.stdout)
        assert (result.returncode == 0) == report["ok"] == success, report
        return report

    def reject_in(message, *args):
        report = run_in(*args, success=False)
        assert any(message in e["message"] for e in report["errors"]), report

    def make_apk(out_dir, pkg):
        mf = out_dir / f"{pkg}.xml"
        mf.write_text(f"""<manifest xmlns:android="http://schemas.android.com/apk/res/android"
            package="{pkg}" android:versionCode="1">
            <application android:hasCode="false" android:testOnly="true" android:label="{label}"/>
        </manifest>""")
        unsigned, signed = out_dir / f"{pkg}-unsigned.apk", out_dir / f"{pkg}.apk"
        subprocess.run([tools / "aapt2", "link", "--manifest", mf, "--min-sdk-version", "24",
                        "--target-sdk-version", "36", "-I", tools.parents[1] / "platforms/android-36/android.jar",
                        "-o", unsigned], check=True)
        subprocess.run([tools / "apksigner", "sign", "--ks", debug_keystore(), "--ks-pass", "pass:android",
                        "--ks-key-alias", "androiddebugkey", "--out", signed, unsigned], check=True)
        return signed

    # Local Maven repository publishing transitive APK helpers and a non-APK JAR.
    repo = Path(directory) / "m2"
    apk_tmp = Path(directory) / "maven-apks"
    apk_tmp.mkdir()
    base_apk = make_apk(apk_tmp, "tandoor.example.helper.mavenbase")
    top_apk = make_apk(apk_tmp, "tandoor.example.helper.maventop")
    for group_path, name, pom, artifact in [
        ("tandoor/fixture/helper-base/1.0", "helper-base-1.0.apk",
         "<project><groupId>tandoor.fixture</groupId><artifactId>helper-base</artifactId><version>1.0</version><packaging>apk</packaging></project>",
         base_apk),
        ("tandoor/fixture/helper-top/1.0", "helper-top-1.0.apk",
         """<project><groupId>tandoor.fixture</groupId><artifactId>helper-top</artifactId><version>1.0</version><packaging>apk</packaging>
         <dependencies><dependency><groupId>tandoor.fixture</groupId><artifactId>helper-base</artifactId><version>1.0</version><type>apk</type></dependency></dependencies></project>""",
         top_apk),
    ]:
        dest = repo / group_path
        dest.mkdir(parents=True)
        (dest / name.replace(".apk", ".pom")).write_text(pom)
        shutil.copyfile(artifact, dest / name)
    bad = repo / "tandoor/fixture/not-apk/1.0"
    bad.mkdir(parents=True)
    (bad / "not-apk-1.0.pom").write_text(
        "<project><groupId>tandoor.fixture</groupId><artifactId>not-apk</artifactId><version>1.0</version><packaging>jar</packaging></project>")
    (bad / "not-apk-1.0.jar").write_bytes(b"PK\x05\x06" + b"\x00" * 18)

    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a, **kw):
            super().__init__(*a, directory=str(repo), **kw)
        def log_message(self, *a):
            pass

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = srv.server_address[1]
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        root_xdl = proj / "tandoor.xdl"
        root_xdl.write_text(root_xdl.read_text().replace(
            'defaultVariant "debug"',
            f'defaultVariant "debug"\n  repositories [:google, :mavenCentral, "http://127.0.0.1:{port}/"]'))

        # Project helper application module.
        helper_mod = proj / "helper"
        (helper_mod / "src/main").mkdir(parents=True)
        (helper_mod / "src/main/AndroidManifest.xml").write_text(
            f'<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:label="{label}"/></manifest>')
        (helper_mod / "src/main/java/tandoor/example/helper/ProjectHelper.java").parent.mkdir(parents=True)
        (helper_mod / "src/main/java/tandoor/example/helper/ProjectHelper.java").write_text(
            "package tandoor.example.helper; public class ProjectHelper {}")
        (helper_mod / "tandoor.xdl").write_text("""androidApplication {
  namespace "tandoor.example.helper.project"
  applicationId "tandoor.example.helper.project"
  versionCode 1
  versionName "1.0"
  targetSdk 36
}
""")

        # Application with Maven (transitive) + project helpers.
        app_manifest = proj / "app/src/main/AndroidManifest.xml"
        app_manifest.write_text(app_manifest.read_text().replace("<application ", """<queries>
        <package android:name="tandoor.example.helper.maventop"/>
        <package android:name="tandoor.example.helper.mavenbase"/>
        <package android:name="tandoor.example.helper.project"/>
    </queries>
    <application """))
        app_test = proj / "app/src/androidTest/kotlin/tandoor/example/HelperCheckTest.kt"
        app_test.parent.mkdir(parents=True)
        app_test.write_text("""package tandoor.example
import org.junit.Test
import org.junit.Assert.assertEquals
import androidx.test.platform.app.InstrumentationRegistry
class HelperCheckTest {
    @Test fun installedHelpers() {
        val pm = InstrumentationRegistry.getInstrumentation().targetContext.packageManager
        for (pkg in listOf("tandoor.example.helper.maventop", "tandoor.example.helper.mavenbase", "tandoor.example.helper.project")) {
            val info = pm.getApplicationInfo(pkg, 0)
            assertEquals("HELPER_LABEL", pm.getApplicationLabel(info).toString())
        }
    }
}
""".replace("HELPER_LABEL", label))
        app_xdl = proj / "app/tandoor.xdl"
        base_app_xdl = app_xdl.read_text()

        # Android Test Orchestrator must remain refused so tests cannot silently run without isolation.
        app_xdl.write_text(base_app_xdl.replace("androidApplication {", """androidApplication {
  testing { device { runner "androidx.test.runner.AndroidJUnitRunner", helpers ["androidx.test:orchestrator:1.5.0"] } }
  testDependencies { device { implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] } }"""))
        reject_in("Android Test Orchestrator", ":app", "--assemble-only")

        # Non-APK Maven helper must be rejected strictly.
        app_xdl.write_text(base_app_xdl.replace("androidApplication {", """androidApplication {
  testing { device { runner "androidx.test.runner.AndroidJUnitRunner", helpers ["tandoor.fixture:not-apk:1.0"] } }
  testDependencies { device { implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] } }"""))
        reject_in("non-APK", ":app", "--assemble-only")

        # Valid Maven (transitive) + project helpers.
        app_xdl.write_text(base_app_xdl.replace("androidApplication {", """androidApplication {
  testing { device { runner "androidx.test.runner.AndroidJUnitRunner", helpers ["tandoor.fixture:helper-top:1.0", :projects.helper] } }
  testDependencies { device { implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] } }"""))
        app_report = run_in(":app", "--assemble-only")
        assert [Path(p).name for p in app_report["helperApks"]] == [
            "helper-top-1.0.apk", "helper-base-1.0.apk", "helper-debug.apk"], app_report
        for p in [app_report["apk"], app_report["testApk"], *app_report["helperApks"]]:
            subprocess.run([tools / "apksigner", "verify", p], check=True)

        # Library instrumentation tests (:greeting, self-instrumenting, accessing internal Kotlin + library res).
        greeting = proj / "greeting"
        (greeting / "src/main/res/values").mkdir(parents=True)
        (greeting / "src/main/res/values/strings.xml").write_text(
            '<resources><string name="greeting_title">Greeting Lib</string></resources>')
        (greeting / "src/main/kotlin/tandoor/example/greeting/InternalGreeting.kt").write_text(
            'package tandoor.example.greeting\ninternal fun secretWord(): String = "tandoor-internal"\n')
        lib_test = greeting / "src/androidTest/kotlin/tandoor/example/greeting/GreetingDeviceTest.kt"
        lib_test.parent.mkdir(parents=True)
        lib_test.write_text("""package tandoor.example.greeting
import org.junit.Test
import org.junit.Assert.assertEquals
import androidx.test.platform.app.InstrumentationRegistry
class GreetingDeviceTest {
    @Test fun librarySelfInstrumented() {
        val inst = InstrumentationRegistry.getInstrumentation()
        assertEquals("tandoor.example.greeting.test", inst.context.packageName)
        assertEquals("tandoor.example.greeting.test", inst.targetContext.packageName)
        assertEquals("tandoor-internal", secretWord())
        assertEquals("Greeting Lib", inst.targetContext.getString(R.string.greeting_title))
    }
}
""")
        (greeting / "tandoor.xdl").write_text("""androidLibrary {
  namespace "tandoor.example.greeting"
  testing {
    targetSdk 36
    device { runner "androidx.test.runner.AndroidJUnitRunner" }
  }
  testDependencies {
    unit { implementation [:libs.junit] }
    device { implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] }
  }
}
""")
        lib_report = run_in(":greeting", "--assemble-only")
        assert "apk" not in lib_report, lib_report
        lib_apk = Path(lib_report["testApk"])
        subprocess.run([tools / "apksigner", "verify", lib_apk], check=True)
        lib_mf = ET.parse(lib_apk.parent / "AndroidManifest.xml")
        assert lib_mf.getroot().get("package") == "tandoor.example.greeting.test"
        assert lib_mf.find("instrumentation").get(android + "targetPackage") == "tandoor.example.greeting.test"
        assert lib_mf.find("application").get(android + "testOnly") == "true"

        # Standalone com.android.test module targeting :app (both target-app and selfInstrumenting modes).
        standalone = proj / "standalone"
        (standalone / "src/main/kotlin/tandoor/example/standalone").mkdir(parents=True)
        (standalone / "src/main/AndroidManifest.xml").write_text("""<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <queries><package android:name="tandoor.example"/></queries>
</manifest>""")
        standalone_src = standalone / "src/main/kotlin/tandoor/example/standalone/StandaloneDeviceTest.kt"
        standalone_src.write_text("""package tandoor.example.standalone
import org.junit.Test
import org.junit.Assert.assertEquals
import androidx.test.platform.app.InstrumentationRegistry
class StandaloneDeviceTest {
    @Test fun targetsApp() {
        val inst = InstrumentationRegistry.getInstrumentation()
        assertEquals("tandoor.example.standalone", inst.context.packageName)
        assertEquals("tandoor.example", inst.targetContext.packageName)
        assertEquals("tandoor.example.MainActivity", tandoor.example.MainActivity::class.java.name)
    }
}
""")
        standalone_xdl = standalone / "tandoor.xdl"
        standalone_xdl.write_text("""androidTest {
  app :projects.app
  namespace "tandoor.example.standalone"
  targetSdk 36
  dependencies {
    compileOnly [:projects.app]
    implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"]
  }
  testing {
    device { runner "androidx.test.runner.AndroidJUnitRunner" }
  }
}
""")
        standalone_report = run_in(":standalone", "--assemble-only")
        standalone_apk = Path(standalone_report["testApk"])
        for p in (standalone_report["apk"], standalone_apk):
            subprocess.run([tools / "apksigner", "verify", p], check=True)
        st_mf = ET.parse(standalone_apk.parent / "AndroidManifest.xml")
        assert st_mf.getroot().get("package") == "tandoor.example.standalone"
        assert st_mf.find("instrumentation").get(android + "targetPackage") == "tandoor.example"
        assert st_mf.find("application").get(android + "testOnly") == "true"

        # tandoor lock --offline must preserve all three device targets and helper locks.
        subprocess.run(["tandoor", "lock", "--offline"], cwd=proj, check=True)
        locked = ["--offline", "--locked"]
        before = {
            "app": digest(Path(app_report["apk"])),
            "app_test": digest(Path(app_report["testApk"])),
            "helper": digest(Path(app_report["helperApks"][-1])),
            "lib_test": digest(lib_apk),
            "standalone_test": digest(standalone_apk),
        }
        shutil.rmtree(proj / ".tandoor")
        r_app = run_in(":app", *locked, "--assemble-only")
        r_lib = run_in(":greeting", *locked, "--assemble-only")
        r_st = run_in(":standalone", *locked, "--assemble-only")

        def check_clean_build():
            assert before == {
                "app": digest(Path(r_app["apk"])),
                "app_test": digest(Path(r_app["testApk"])),
                "helper": digest(Path(r_app["helperApks"][-1])),
                "lib_test": digest(Path(r_lib["testApk"])),
                "standalone_test": digest(Path(r_st["testApk"])),
            }, "clean rebuild APKs differed"

        check_clean_build()
        # A cold batch must reproduce the single-target reports and all five APKs.
        shutil.rmtree(proj / ".tandoor")
        batch = ["tandoor", "device-test", "--once", "--json", *locked, "--assemble-only"]
        reports = json.loads(subprocess.check_output([*batch, ":app", ":greeting", ":standalone"], cwd=proj))
        assert reports == [r_app, r_lib, r_st], reports
        check_clean_build()
        lock_bytes = (proj / "tandoor.lock").read_bytes()
        reverse = [*batch, ":standalone", ":greeting", ":app"]
        assert json.loads(subprocess.check_output(reverse, cwd=proj)) == reports[::-1]
        check_clean_build()
        # A later failure must yield a single error object with no partial array.
        reject_in("there is no module :missing", ":greeting", ":missing", *locked, "--assemble-only")
        original = lib_test.read_text()
        lib_test.write_text(original + "\nfun broken() = noSuchDeviceMethod()\n")
        reject_in(":greeting@androidTest kotlin", ":app", ":greeting", ":standalone", *locked, "--assemble-only")
        check_clean_build()  # no incomplete APK replaced the last successful one
        lib_test.write_text(original)
        assert json.loads(subprocess.check_output(reverse, cwd=proj)) == reports[::-1]
        check_clean_build()
        assert (proj / "tandoor.lock").read_bytes() == lock_bytes
        assert not (proj / ".tandoor/debug/busy").exists()

        if device:
            dev_opts = [*locked, "--device", device]
            check_results(run_in(":app", *dev_opts), {"tandoor.example.HelperCheckTest#installedHelpers": "passed"})
            check_results(run_in(":greeting", *dev_opts), {"tandoor.example.greeting.GreetingDeviceTest#librarySelfInstrumented": "passed"})
            check_results(run_in(":standalone", *dev_opts), {"tandoor.example.standalone.StandaloneDeviceTest#targetsApp": "passed"})

        # Switch :standalone to selfInstrumenting true and verify manifest + clean rebuild (+ live run).
        standalone_xdl.write_text(standalone_xdl.read_text().replace("androidTest {", "androidTest {\n  selfInstrumenting true"))
        standalone_src.write_text(r"""package tandoor.example.standalone
import android.os.Bundle
import java.io.File
import org.junit.Test
import org.junit.Assert.assertEquals
import androidx.test.platform.app.InstrumentationRegistry
class StandaloneDeviceTest {
    @Test fun selfInstrumented() {
        val inst = InstrumentationRegistry.getInstrumentation()
        assertEquals("tandoor.example.standalone", inst.context.packageName)
        assertEquals("tandoor.example.standalone", inst.targetContext.packageName)
        val info = inst.targetContext.packageManager.getApplicationInfo("tandoor.example", 0)
        assertEquals("tandoor.example", info.packageName)
    }

    // Simulate AndroidX Benchmark's file report without running ART profiling.
    @Test fun startup() = report("startup")
    @Test fun baseline() = report("baseline")
    @Test fun invalidReport() = report("invalidReport", mismatchedPath = true)
    @Test fun invalidRules() = report("invalidRules")

    private fun report(method: String, mismatchedPath: Boolean = false) {
        val dir = InstrumentationRegistry.getArguments().getString("additionalTestOutputDir") ?: return
        val inst = InstrumentationRegistry.getInstrumentation()
        check(dir.startsWith("/sdcard/Android/media/${inst.context.packageName}/tandoor-"))
        check(File(dir).isDirectory)
        val kind = if (method == "baseline") "baseline" else "startup"
        val prefix = "StandaloneDeviceTest_${method}-$kind-prof"
        val dated = "$prefix-2026-12-25-12-00-00.txt"
        val activity = "Ltandoor/example/MainActivity;"
        val onCreate = "HSP${activity}->onCreate(Landroid/os/Bundle;)V"
        // A valid stable alias must not rescue a mismatched dated report.
        for (name in listOf("$prefix.txt", dated)) {
            val file = File(dir, name)
            file.writeText(when {
                name != dated -> "Ltandoor/example/Alias;"
                method == "baseline" -> "Ltandoor/example/Feed;\r\n"
                method == "invalidRules" -> "Lbad"
                else -> "$onCreate\n$activity\n$onCreate\n"
            })
            val path = if (mismatchedPath && name == dated) "$dir/other.txt" else file.path
            inst.sendStatus(2, Bundle().apply {
                putString("additionalTestOutputFile_$name", path)
            })
        }
        inst.sendStatus(2, Bundle().apply {
            putString("android.studio.v3display.benchmark.outputDirPath", dir)
            putString("android.studio.v3display.benchmark", "Startup profile: [$dated](file://$dated)")
        })
    }
}
""")
        # Toggling selfInstrumenting changes runtime packaging and must invalidate tandoor.lock.
        reject_in("does not fit the build files", ":standalone", *locked, "--assemble-only")
        self_report = run_in(":standalone", "--assemble-only")
        subprocess.run(["tandoor", "lock", "--offline"], cwd=proj, check=True)
        self_mf = ET.parse(Path(self_report["testApk"]).parent / "AndroidManifest.xml")
        assert self_mf.getroot().get("package") == "tandoor.example.standalone"
        assert self_mf.find("instrumentation").get(android + "targetPackage") == "tandoor.example.standalone"
        self_digest = digest(Path(self_report["testApk"]))
        shutil.rmtree(proj / ".tandoor")
        assert digest(Path(run_in(":standalone", *locked, "--assemble-only")["testApk"])) == self_digest
        if device:
            case = "tandoor.example.standalone.StandaloneDeviceTest#"
            ordinary = run_in(":standalone", *dev_opts)
            check_results(ordinary, {case + m: "passed" for m in
                                     ("selfInstrumented", "startup", "baseline", "invalidReport", "invalidRules")})
            assert "profiles" not in ordinary, ordinary

            dest = proj / "generated profiles"
            capture = [":standalone", *dev_opts, "--profile-output", dest, "--only", case + "startup"]
            result = run_in(*capture)
            check_results(result, {case + "startup": "passed"})
            files = [dest / name for name in ("baseline-prof.txt", "startup-prof.txt")]
            assert result["profiles"] == [{"path": str(p), "rules": 2} for p in files], result
            expected = (b"Ltandoor/example/MainActivity;\n"
                        b"HSPLtandoor/example/MainActivity;->onCreate(Landroid/os/Bundle;)V")
            assert {p: p.read_bytes() for p in dest.iterdir()} == dict.fromkeys(files, expected)
            files[0].write_bytes(b"preserve this edit")
            reject_in("--profile-output requires a new directory", *capture)
            assert files[0].read_bytes() == b"preserve this edit" and files[1].read_bytes() == expected

            # Keep the exact AndroidX inputs for replay, including line endings, order and duplicates.
            kept = proj / "private profiles"
            replay = [":standalone", *dev_opts, "--profile-output", kept, "--keep-profile-inputs",
                      "--only", case + "startup", "--only", case + "baseline"]
            retained = run_in(*replay)
            check_results(retained, {case + m: "passed" for m in ("startup", "baseline")})
            baseline, startup = (kept / p.name for p in files)
            inputs = kept / "inputs"
            assert set(kept.iterdir()) == {baseline, startup, inputs}
            assert retained["profiles"] == [{"path": str(baseline), "rules": 3},
                                            {"path": str(startup), "rules": 2}], retained
            assert retained.keys() == result.keys()
            assert baseline.read_bytes() == b"Ltandoor/example/Feed;\n" + expected
            assert startup.read_bytes() == expected
            activity, method = expected.split(b"\n")
            originals = {
                inputs / "StandaloneDeviceTest_startup-startup-prof-2026-12-25-12-00-00.txt":
                    b"\n".join((method, activity, method, b"")),
                inputs / "StandaloneDeviceTest_baseline-baseline-prof-2026-12-25-12-00-00.txt":
                    b"Ltandoor/example/Feed;\r\n",
            }
            assert not inputs.is_symlink() and all(not p.is_symlink() for p in originals)
            assert {p: p.read_bytes() for p in inputs.iterdir()} == originals
            edited = next(iter(originals))
            edited.write_bytes(b"preserve raw input")
            reject_in("--profile-output requires a new directory", *replay)
            assert edited.read_bytes() == b"preserve raw input"

            # An error during merge must not expose even the already pulled files.
            bad = proj / "bad rules"
            reject_in("invalid AndroidX profile descriptor", ":standalone", *dev_opts,
                      "--profile-output", bad, "--keep-profile-inputs", "--only", case + "invalidRules")
            assert not bad.exists()

            # Both tests pass on device. Neither supplies a usable file report.
            for method in ("selfInstrumented", "invalidReport"):
                output = proj / method
                reject_in("missing, ambiguous or invalid AndroidX profile report", ":standalone",
                          *dev_opts, "--profile-output", output, "--only", case + method)
                assert not output.exists()
        print("Verified Maven/project helpers, library androidTest, and standalone com.android.test"
              + (f" on {device}" if device else " (assemble-only)"), flush=True)
    finally:
        srv.shutdown()
        srv.server_close()


def check_release_profile(project, device, adb):
    """Require Android 16 to actually compile the installed APK with the sidecar."""
    source = project / "app/src/main"
    java = source / "java/test/dm/Main.java"
    java.parent.mkdir(parents=True)
    example = Path(__file__).resolve().parents[1] / "example"
    shutil.copyfile(example / "tandoor.xdl", project / "tandoor.xdl")
    shutil.copytree(example / "gradle", project / "gradle")
    (project / "app/tandoor.xdl").write_text("""androidApplication {
  namespace "test.dm"
  applicationId "test.dm"
  versionCode 1
  versionName "1.0"
  targetSdk 36
  buildTypes [release: { signing :debug }]
}
""")
    (source / "AndroidManifest.xml").write_text("""<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <application android:label="Test">
        <activity android:name=".Main" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN"/>
                <category android:name="android.intent.category.LAUNCHER"/>
            </intent-filter>
        </activity>
    </application>
</manifest>""")
    java.write_text("package test.dm; public class Main extends android.app.Activity { public void hello() {} }")
    (source / "baseline-prof.txt").write_text("Ltest/dm/Main;\nHSPLtest/dm/Main;->hello()V\n")
    subprocess.run(["tandoor", "run", "--once", "--variant", "release", "--device", device],
                   env=dict(os.environ, TANDOOR_HEAP="1g", TANDOOR_THREADS="2"), cwd=project, check=True)
    dump = subprocess.check_output([*adb, "shell", "pm", "art", "dump", "test.dm"], text=True, timeout=60)
    assert "[test.dm]" in dump and any("[status=speed-profile]" in line and "[reason=install-dm]" in line
                                       for line in dump.splitlines()), dump
    print("ART used the baseline profile at install time", flush=True)


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--device")
parser.add_argument("--expect-avd", help="Check the emulator name before installing the APKs")
parser.add_argument("--expect-api", type=int, help="Check the Android API level before installing the APKs")
parser.add_argument("--suite", choices=("all", "core", "extended"), default="all",
                    help="Which device test suite to run: core, extended (helpers/library/standalone), or all")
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
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    if args.suite in ("all", "core"):
        root = Path(directory) / "app & library"
        shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                        ignore=shutil.ignore_patterns(".tandoor"))
        app = root / "app"
        manifest = app / "src/main/AndroidManifest.xml"
        manifest.write_text(manifest.read_text().replace("<application ", """<queries>
        <package android:name="tandoor.example.helper.one"/>
        <package android:name="tandoor.example.helper.two"/>
    </queries>
    <application """))
        build = app / "tandoor.xdl"
        build.write_text(build.read_text().replace("androidApplication {", """androidApplication {
  testing { device { runner "androidx.test.runner.AndroidJUnitRunner", animationsDisabled true,
    applicationId "tandoor.example.checks", namespace "tandoor.example.testing",
    runnerArguments [message: "it's a test"] } }
  testDependencies { device { implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"] } }"""))
        source = app / "src/androidTest/kotlin/tandoor/example/DeviceTest.kt"
        source.parent.mkdir(parents=True)
        source.write_text("""package tandoor.example
import org.junit.Test
import org.junit.Ignore
import org.junit.Assert.assertEquals
import androidx.test.platform.app.InstrumentationRegistry
class DeviceTest {
    @Test fun target() {
        assertEquals("it's a test", InstrumentationRegistry.getArguments().getString("message"))
        assertEquals("tandoor.example.checks", InstrumentationRegistry.getInstrumentation().context.packageName)
        val c = InstrumentationRegistry.getInstrumentation().targetContext
        assertEquals("tandoor.example", c.packageName)
        assertEquals("Tandoor example", c.getString(R.string.app_name))
        assertEquals("tandoor.example.MainActivity", MainActivity::class.java.name)
    }
    @Test @Ignore fun skip() {}
}
""")
        extra = app / "src/androidTestDebug/java/tandoor/example/ExtraTest.java"
        extra.parent.mkdir(parents=True)
        extra.write_text("""package tandoor.example;
public class ExtraTest {
    @org.junit.Test public void failure() { org.junit.Assert.fail("debug <&>"); }
    @org.junit.Test public void helpers() throws Exception {
        android.content.pm.PackageManager pm = androidx.test.platform.app.InstrumentationRegistry
            .getInstrumentation().getTargetContext().getPackageManager();
        for (String name : new String[] {"one", "two"}) {
            android.content.pm.ApplicationInfo app = pm.getApplicationInfo("tandoor.example.helper." + name, 0);
            org.junit.Assert.assertEquals("HELPER_LABEL", pm.getApplicationLabel(app).toString());
        }
    }
}
""".replace("HELPER_LABEL", root.parent.name))
        lock = root / "tandoor.lock"
        original = lock.read_bytes()
        reject("--helper-apk needs a file", "--helper-apk")
        reject("--helper-apk needs a file", "--helper-apk", "--json")
        reject("without --assemble-only", "--helper-apk", "test.apk", "--assemble-only")
        reject("existing .apk", "--helper-apk", "missing.apk")
        run("--locked", "--assemble-only", success=False)
        assert original == lock.read_bytes()
        report = run("--assemble-only")
        apk, tests = map(Path, (report["apk"], report["testApk"]))
        before = digest(apk), digest(tests)
        subprocess.run([tools / "apksigner", "verify", tests], check=True)
        manifest = ET.parse(tests.parent / "AndroidManifest.xml")
        android = "{http://schemas.android.com/apk/res/android}"
        assert manifest.getroot().get("package") == "tandoor.example.checks"
        assert manifest.find("instrumentation").get(android + "targetPackage") == "tandoor.example"
        assert manifest.find("application").get(android + "testOnly") == "true"
        subprocess.run(["tandoor", "lock", "--offline"], cwd=root, check=True)
        locked = ["--offline", "--locked"]
        invalid = [*locked, "--device", "no-such-device"]
        (root / "invalid.apk").write_bytes(b"bad apk")
        reject("cannot read APK package name", *invalid, "--helper-apk", "invalid.apk")
        for built in (apk, tests):
            reject("conflicts with the app", *invalid, "--helper-apk", built)
        if device:
            options = [*locked, "--device", device]
            target = "tandoor.example.DeviceTest#target"
            skip = "tandoor.example.DeviceTest#skip"
            helpers = "tandoor.example.ExtraTest#helpers"
            first, second = helper("one"), helper("two")
            reject("another helper", *options, "--helper-apk", first, "--helper-apk", first.name)
            result = run(*options, "--helper-apk", first.name, "--helper-apk", second, success=False)
            assert [Path(p).resolve() for p in result["helperApks"]] == [first.resolve(), second.resolve()]
            suite = check_results(result, {target: "passed", skip: "skipped", helpers: "passed",
                                           "tandoor.example.ExtraTest#failure": "failed"})
            assert "debug <&>" in suite.find("testcase/failure").text
            assert "debug <&>" in result["failures"][0]["trace"]
            # Android must reject an unsigned replacement. Both helpers should still be installed.
            reject("unsigned one.apk", *options, "--helper-apk", "unsigned one.apk", "--only", target)
            check_results(run(*options, "--only", helpers), {helpers: "passed"})
            # File helpers imported from Gradle are relative to the module. They
            # precede explicit APKs and stay outside the app and runner classpaths.
            original_build = build.read_text()
            build.write_text(original_build.replace("device { runner", 'device { helpers [{ files ["../helper one.apk"] }], runner'))
            reject("another helper", *options, "--helper-apk", first)
            both = run(*options, "--helper-apk", second, "--only", helpers)
            assert [Path(p).resolve() for p in both["helperApks"]] == [first.resolve(), second.resolve()]
            check_results(both, {helpers: "passed"})
            build.write_text(original_build)
            check_results(run(*options, "--only", target), {target: "passed"})
        extra.unlink()
        run(*locked, "--assemble-only")
        after = digest(apk), digest(tests)
        assert before[0] == after[0] and before[1] != after[1]
        shutil.rmtree(root / ".tandoor")
        run(*locked, "--assemble-only")
        assert (digest(apk), digest(tests)) == after
        if device:
            check_results(run(*options), {target: "passed", skip: "skipped"})
            if args.expect_api == 36:
                check_release_profile(Path(directory) / "profile", device, adb)
    if args.suite in ("all", "extended"):
        check_helpers_library_and_standalone(directory, tools, device)
