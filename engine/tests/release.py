"""Check flavor precedence, package filters, external signing and incremental outputs."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile, ZIP_STORED


def run(command, variant, *flags, success=True):
    p = subprocess.run(["kiln", command, "--variant", variant, "--json", "--once", *flags],
                       cwd=root, stdout=subprocess.PIPE, text=True)
    report = json.loads(p.stdout)
    assert (p.returncode == 0) == report["ok"] == success, report
    return report


def add(file, data):
    path = root / "app/src/main" / file
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(data)


with TemporaryDirectory() as directory:
    root = Path(directory)
    example = Path(__file__).resolve().parents[1] / "example"
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    (root / "kiln.xdl").write_text((example / "kiln.xdl").read_text().replace('"debug"', '"demoDebug"'))
    shutil.copytree(example / "gradle", root / "gradle")
    add("AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:name=".App"/></manifest>')
    add("java/test/kiln/App.java", "package test.kiln; public class App extends android.app.Application {}")
    for locale in ["", "-fr", "-de"]:
        add(f"res/values{locale}/strings.xml", f'<resources><string name="label">title{locale}</string></resources>')
    for name in ["assets/example.dat", "res/raw/entry.dat", "resources/data.dat"]:
        add(name, "abcd" * 400)
    for abi in ["arm64-v8a", "x86_64"]:
        add(f"jniLibs/{abi}/libdemo.so", "fixture")
    config = root / "app/kiln.xdl"
    original = """androidApplication {
  namespace "test.kiln"
  applicationId "test.kiln"
  versionCode 1
  versionName "base"
  targetSdk 36
  resValues ["string/generated_label": "A & B < C", "integer/count": "12", "color/tint": "#ff1122"]
  flavors [
    demo: { dimension :tier, resValues ["integer/count": "17", "color/tint": "#bbbbbb"], applicationId "test.demo", versionCode 17, versionName "demo", targetSdk 35, signing :debug },
    full: { dimension :tier }
  ]
  buildTypes [release: { unsigned true, resValues ["color/tint": "#cccccc"], versionNameSuffix "-stable" }]
  packaging {
    noCompress [".dat"]
    locales ["fr"]
    nativeLibraries { abiFilters ["arm64-v8a"] }
  }
  variants [demoRelease: { dependencies { implementation ["junit:junit:4.13.2"] } }]
}"""
    config.write_text(original)
    demo = run("build", "demoRelease")
    def resources(file):
        return subprocess.check_output([tools / "aapt2", "dump", "resources", file], text=True)

    assert demo["signed"]
    values = resources(demo["apk"])
    assert '() "A & B < C"' in values and "() 17" in values and "() #ffcccccc" in values, values
    subprocess.run([tools / "apksigner", "verify", demo["apk"]], check=True)
    badging = subprocess.check_output([tools / "aapt2", "dump", "badging", demo["apk"]], text=True)
    assert "name='test.demo' versionCode='17' versionName='demo-stable'" in badging
    assert "targetSdkVersion:'35'" in badging
    full = run("build", "fullRelease")
    apk = Path(full["apk"])
    assert "() 12" in resources(apk)
    assert not full["signed"] and apk.name.endswith("-unsigned.apk")
    assert subprocess.run([tools / "apksigner", "verify", apk], capture_output=True).returncode != 0
    subprocess.run([tools / "zipalign", "-c", "4", apk], check=True)
    assert "signed APK" in str(run("run", "fullRelease", "--locked", success=False))
    with ZipFile(apk) as archive:
        assert "lib/arm64-v8a/libdemo.so" in archive.namelist()
        assert "lib/x86_64/libdemo.so" not in archive.namelist()
        entries = [e for e in archive.infolist() if e.filename.endswith(".dat")]
        assert len(entries) == 3 and all(e.compress_type == ZIP_STORED for e in entries)
    locales = subprocess.check_output([tools / "aapt2", "dump", "configurations", apk], text=True)
    assert "fr" in locales and "de" not in locales
    flags = ["--locked", "--offline"]
    bundle = Path(run("build", "fullRelease", "--bundle", *flags)["bundle"])
    with ZipFile(bundle) as archive:
        assert not any(n.endswith((".RSA", ".SF")) for n in archive.namelist())
        assert b"**.[dD][aA][tT]" in archive.read("BundleConfig.pb")
        assert b"junit" not in archive.read("BUNDLE-METADATA/com.android.tools.build.libraries/dependencies.pb")
    config.write_text(original.replace("unsigned true", "signing :debug").replace('".dat"', '".other"'))
    config.write_text(config.read_text().replace('"string/generated_label": "A & B < C", ', ''))
    signed = run("build", "fullRelease", *flags)
    assert "string/generated_label" not in resources(signed["apk"])
    assert signed["signed"]
    subprocess.run([tools / "apksigner", "verify", signed["apk"]], check=True)
    with ZipFile(signed["apk"]) as archive:
        assert archive.getinfo("assets/example.dat").compress_type != ZIP_STORED
    config.write_text(original)
    run("build", "fullRelease", *flags)
    run("build", "fullRelease", "--bundle", *flags)
    expected = apk.read_bytes(), bundle.read_bytes()
    shutil.rmtree(root / ".kiln")
    run("build", "fullRelease", *flags)
    run("build", "fullRelease", "--bundle", *flags)
    assert expected == (apk.read_bytes(), bundle.read_bytes())
