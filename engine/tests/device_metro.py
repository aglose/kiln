"""Check generated androidTest classes and clean APK parity without a device."""
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from generated_assets import dex_contains, tandoor
from metro_edits import write


def check(root):
    write(root / "tandoor.xdl", """project {
  name "device-metro"
  tools { kotlin "2.4.21", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    app = root / "app"
    write(app / "tandoor.xdl", """androidApplication {
  namespace "demo.browser"
  applicationId "demo.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildConfig [LABEL: "example"]
  metro { version "1.6.0" }
  testing { device { runner "android.app.Instrumentation", applicationId "demo.checks" } }
}
""")
    write(app / "src/main/AndroidManifest.xml",
          '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application/></manifest>')
    write(app / "src/main/kotlin/Main.kt", "package demo.browser\nclass Main\n")
    source = app / "src/androidTest/kotlin/StubModule.kt"
    write(source, """package demo.browser.test
import dev.zacsweers.metro.BindingContainer
import dev.zacsweers.metro.ContributesTo
import dev.zacsweers.metro.Provides

abstract class AppScope private constructor()

@BindingContainer
@ContributesTo(AppScope::class)
class StubModule {
    @Provides fun label(): String = BuildConfig.LABEL
}
""")

    def assemble(*flags):
        report = tandoor(root, "device-test", ":app", "--variant", "debug", "--assemble-only", "--once", *flags)
        return Path(report["apk"]), Path(report["testApk"])

    apk, test = assemble()
    original = apk.read_bytes()
    config = root / ".tandoor/debug/app@androidTest/generated/java/demo/browser/test/BuildConfig.java"
    text = config.read_text()
    assert 'APPLICATION_ID = "demo.checks"' in text and 'LABEL = "example"' in text, text
    assert "VERSION_CODE" not in text and "VERSION_NAME" not in text, text
    factory = b"Ldemo/browser/test/StubModule$LabelMetroFactory;"
    with ZipFile(test) as z:
        assert dex_contains(z, b"Ldemo/browser/test/BuildConfig;")
        assert dex_contains(z, factory)
    with ZipFile(apk) as z:
        assert not dex_contains(z, factory)

    write(source, "package demo.browser.test\nclass StubModule\n")
    locked = ("--offline", "--locked")
    apk, test = assemble(*locked)
    with ZipFile(test) as z:
        assert not dex_contains(z, factory)
    edited = test.read_bytes()
    assert apk.read_bytes() == original
    shutil.rmtree(root / ".tandoor")
    apk, test = assemble(*locked)
    assert apk.read_bytes() == original and test.read_bytes() == edited


if __name__ == "__main__":
    with TemporaryDirectory(prefix="tandoor-device-metro-") as directory:
        check(Path(directory))
