"""Exercise the local split comparison with real, independent unsigned bundles."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from homesafe import Blocked
from homesafe_splits import _environment, _pin_tool, compare_splits

PACKAGE = "org.example.parity"
ABIS = ("arm64-v8a", "x86_64")
MANIFEST = f"""<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{PACKAGE}" android:versionCode="1" android:versionName="1">
  <uses-sdk android:minSdkVersion="24" android:targetSdkVersion="36"/>
  <application android:label="@string/title" android:hasCode="false">
    <activity android:name="android.app.Activity" android:exported="false"/>
    <activity-alias android:name=".Icon" android:targetActivity="android.app.Activity" android:exported="true">
      <intent-filter>
        <action android:name="android.intent.action.MAIN"/>
        <category android:name="android.intent.category.LAUNCHER"/>
      </intent-filter>
    </activity-alias>
  </application>
</manifest>"""


def build(root, jar, env, *, change_native=False, change_asset=False, change_spanish=False):
    root.mkdir()
    sdk = Path(env["ANDROID_HOME"])
    aapt = sdk / "build-tools/36.0.0/aapt2"
    (root / "AndroidManifest.xml").write_text(MANIFEST)
    for locale in ("values", "values-en", "values-es"):
        directory = root / "res" / locale
        directory.mkdir(parents=True)
        title = "modificado" if change_spanish and locale == "values-es" else locale
        (directory / "strings.xml").write_text(f'<resources><string name="title">{title}</string></resources>')
    subprocess.run([aapt, "compile", "--dir", "res", "-o", "res.zip"], cwd=root, env=env, check=True)
    subprocess.run([aapt, "link", "--proto-format", "--manifest", "AndroidManifest.xml",
                    "-I", sdk / "platforms/android-36/android.jar", "-o", "base.apk", "res.zip"],
                   cwd=root, env=env, check=True)
    with ZipFile(root / "base.apk") as linked, ZipFile(root / "base.zip", "w") as module:
        module.writestr("manifest/AndroidManifest.xml", linked.read("AndroidManifest.xml"))
        module.writestr("resources.pb", linked.read("resources.pb"))
        module.writestr("assets/marker.txt", b"changed" if change_asset else b"fixture")
        for abi in ABIS:
            # Opaque marker bytes exercise ABI selection and payload comparison, never loaded.
            marker = b"changed" if change_native and abi == "x86_64" else abi.encode()
            module.writestr(f"lib/{abi}/libmarker.so", marker)
    subprocess.run([Path(env["JAVA_HOME"]) / "bin/java", "-XX:ActiveProcessorCount=2", "-Xmx2g",
                    f"-Duser.home={env['HOME']}", f"-Djava.io.tmpdir={root}", "-jar", jar,
                    "build-bundle", "--modules=base.zip", "--output=app.aab"], cwd=root, env=env, check=True)
    return root / "app.aab"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundletool", type=Path)
    args = parser.parse_args()
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        env = _environment(root, os.environ)
        jar = root / "bundletool.jar"
        _pin_tool(args.bundletool, jar)
        reference = build(root / "reference", jar, env)
        candidate = build(root / "candidate", jar, env)
        options = dict(bundletool=jar, expected_package=PACKAGE, expected_version_code=1,
                       expected_abis=ABIS, env=env)
        result = compare_splits(reference, candidate, **options)
        if result != {"devices": 2, "apks": 7}:
            raise AssertionError(f"expected master, en and ABI per device plus es on x86_64, got {result}")
        # The master asset differs on the first device (arm64), before x86_64.
        changed_asset = build(root / "changed-asset", jar, env, change_asset=True)
        try:
            compare_splits(reference, changed_asset, **options)
        except Blocked as exc:
            if str(exc) != "split assets differ":
                raise
        else:
            raise AssertionError("accepted changed asset")
        changed = build(root / "changed-native", jar, env, change_native=True)
        try:
            compare_splits(reference, changed, **options)
        except Blocked as exc:
            if "native libraries differ" not in str(exc):
                raise
        else:
            raise AssertionError("accepted changed x86_64 library")
        # English and the entire arm64 selection are unchanged.
        changed_text = build(root / "changed-text", jar, env, change_spanish=True)
        try:
            compare_splits(reference, changed_text, **options)
        except Blocked as exc:
            if str(exc) != "split text resources differ":
                raise
        else:
            raise AssertionError("accepted changed Spanish title")
        print("Matched seven APK pairs and rejected changed asset, x86_64 library and Spanish title")


if __name__ == "__main__":
    main()
