#!/usr/bin/env python3
"""Compare KotlinConf Android with a prebuilt Gradle debug APK.

Use a checkout of the pinned revision with :app:androidApp:assembleDebug
already built, JDK 21, Android SDK platform 37.2 and build-tools 36.0.0.
All Tandoor changes happen in a disposable archive. This is a structural
comparison, not a benchmark or a test of device behavior.
"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from duckduckgo_release import dump, resource_table, xml_tree, xml_without_lines
from kotlinconf_core import REVISION, run
from kotlinconf_shared import prepare
from kotlinconf_ui import sha

MODULE = Path("app/androidApp")
APP = ":app:androidApp"
APK = MODULE / "build/outputs/apk/debug/androidApp-debug.apk"

APP_XDL = '''androidApplication {
  java 11
  namespace "com.jetbrains.kotlinconf"
  applicationId "com.jetbrains.kotlinconf"
  compileSdk 37
  compileSdkMinor 2
  minSdk 28
  targetSdk 37
  versionCode 73
  versionName "40.0.5"
  compose {}
  googleServices {}
  metro { version "1.6.1" }
  dependencies {
    implementation [
      :projects.app.shared, :libs.compose.ui.tooling.preview, :libs.androidx.activity.compose,
      :libs.androidx.core.splashscreen, :libs.androidx.navigation3.ui,
      :libs.metrox.android, :libs.metrox.viewmodel.compose,
    ]
  }
  testDependencies { unit { implementation [:libs.junit] } }
  testing { device { runner "androidx.test.runner.AndroidJUnitRunner" } }
  buildTypes [
    debug: { dependencies { implementation [:libs.compose.ui.tooling] } },
    release: { minify true, keepRules [:androidOptimize, "proguard-rules.pro"], unsigned true },
  ]
  packaging { resources { exclude ["/META-INF/AL2.0", "/META-INF/LGPL2.1"] } }
}
'''


def add_application(gradle, tandoor):
    src = gradle / MODULE
    dest = tandoor / MODULE
    shutil.copytree(src / "src", dest / "src")
    for name in ("google-services.json", "proguard-rules.pro"):
        shutil.copyfile(src / name, dest / name)
    (dest / "tandoor.xdl").write_text(APP_XDL)


def dex_classes(archive, *, synthetic=None, version=b"039", required=b"Lorg/jetbrains/kotlinconf/android/MainActivity;"):
    """Read class_def descriptors independently of the D8 multidex partition."""
    classes = set()
    dex = [n for n in archive.namelist() if re.fullmatch(r"classes[0-9]*\.dex", n)]
    for name in dex:
        data = archive.read(name)
        if data[:8] != b"dex\n" + version + b"\0":
            raise ValueError(f"Unexpected DEX format in {name}")
        # The descriptor is string_ids[type_ids[class_defs[i].class_idx]].
        def word(pos):
            return struct.unpack_from("<I", data, pos)[0]
        strings, types = word(60), word(68)
        count, start = word(96), word(100)
        for pos in range(start, start + 32 * count, 32):
            offset = word(strings + 4 * word(types + 4 * word(pos)))
            # Skip the ULEB128 UTF-16 length, preserving MUTF-8 bytes.
            while data[offset] & 128:
                offset += 1
            offset += 1
            descriptor = data[offset:data.index(b"\0", offset)]
            if descriptor in classes:
                raise ValueError(f"Duplicate DEX class {descriptor!r}")
            if synthetic is not None and word(pos + 4) & 0x1000:  # ACC_SYNTHETIC
                synthetic.add(descriptor)
            classes.add(descriptor)
    if required not in classes:
        raise ValueError(f"Missing DEX class {required!r}")
    return len(dex), classes


def verify(apk):
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    subprocess.run([tools / "zipalign", "-c", "-P", "16", "4", apk], check=True)
    subprocess.run([tools / "apksigner", "verify", apk], check=True, stdout=subprocess.DEVNULL)
    badging = dump(apk, "badging")
    for marker in ("package: name='com.jetbrains.kotlinconf' versionCode='73' versionName='40.0.5'",
                   "minSdkVersion:'28'", "targetSdkVersion:'37'",
                   "launchable-activity: name='org.jetbrains.kotlinconf.android.MainActivity'"):
        if marker not in badging:
            raise ValueError(f"{apk.name} lacks {marker}")


def compare(reference, apk):
    for path in reference, apk:
        verify(path)
    if xml_tree(reference, "AndroidManifest.xml") != xml_tree(apk, "AndroidManifest.xml"):
        raise ValueError("Decoded manifests differ")
    if resource_table(reference) != resource_table(apk):
        raise ValueError("Decoded resource tables differ")
    with ZipFile(reference) as gradle, ZipFile(apk) as tandoor:
        left_dex, left = dex_classes(gradle)
        right_dex, right = dex_classes(tandoor)
        print(f"DEX inventories: Gradle {len(left)} classes in {left_dex} files, Tandoor {len(right)} classes in {right_dex} files")
        # The number of dex partitions changes which D8 out-of-line helpers
        # are shared. Retain every delta in the report, even for these helpers.
        synthetic = re.compile(rb".+\$\$ExternalSynthetic(?:BackportWithForwarding|Backport|AutoCloseableForwarder|AutoCloseableDispatcher|ThrowIAE|TypeSwitchClass|Lambda)\d+;")
        different = left ^ right
        unexpected = [d for d in sorted(different) if not synthetic.fullmatch(d) or d.startswith(b"Lorg/jetbrains/kotlinconf/")]
        if unexpected:
            raise ValueError(f"Unexpected DEX class differences ({len(unexpected)}): {unexpected[:10]}")
        app_count = sum(d.startswith(b"Lorg/jetbrains/kotlinconf/") for d in left)
        print(f"All {app_count} KotlinConf classes match by name. D8 helper deltas: -{len(left-right)}, +{len(right-left)}.")

        def entries(z):
            names = z.namelist()
            if len(names) != len(set(names)):
                raise ValueError("Duplicate APK entries")
            return {n: z.getinfo(n).compress_type for n in names if not re.fullmatch(r"classes[0-9]*\.dex", n)}

        names = entries(gradle)
        actual = entries(tandoor)
        if names != actual:
            changed = [(n, names.get(n), actual.get(n)) for n in sorted(names.keys() | actual.keys())
                       if names.get(n) != actual.get(n)]
            raise ValueError(f"Non-DEX entry names or compression methods differ ({len(changed)}). "
                             f"First differences (name, Gradle, Tandoor): {changed[:10]}")
        for name in sorted(names):
            if name in ("resources.arsc", "AndroidManifest.xml"):
                continue  # Already compared in decoded form.
            a, b = gradle.read(name), tandoor.read(name)
            if a == b:
                continue
            if name.startswith("res/") and xml_without_lines(a) is not None and xml_without_lines(a) == xml_without_lines(b):
                continue
            raise ValueError(f"Different APK payload: {name}")
        assets = sum(n.startswith("assets/composeResources/") for n in names)
        native = sum(n.startswith("lib/") and n.endswith(".so") for n in names)
        if assets != 272 or native != 8:
            raise ValueError("Unexpected pinned KotlinConf APK inventory")
        print(f"Verified {len(names)} non-DEX entries including {assets} Compose assets and {native} native libraries")
        return {
            "non_dex_entries": len(names), "compose_assets": assets, "native_libraries": native,
            "kotlinconf_classes": app_count,
            "gradle": {"dex_files": left_dex, "classes": len(left), "apk_bytes": reference.stat().st_size,
                       "apk_sha256": sha(reference.read_bytes())},
            "tandoor": {"dex_files": right_dex, "classes": len(right), "apk_bytes": apk.stat().st_size,
                     "apk_sha256": sha(apk.read_bytes())},
            "only_gradle_d8_helpers": [d.decode("ascii") for d in sorted(left-right)],
            "only_tandoor_d8_helpers": [d.decode("ascii") for d in sorted(right-left)],
        }


def check(source, tandoor, binary, env, offline, export=None):
    setup = ["--offline"] if offline else []
    command = [binary, "build", APP, "--variant", "debug", "--locked", "--json"]

    def build(*flags):
        p = subprocess.run([*command, *flags], cwd=tandoor, env=env, text=True, capture_output=True)
        if p.returncode:
            raise RuntimeError(f"Tandoor Android build failed\n{p.stderr[-1000:]}\n{p.stdout[:1500]}")
        result = json.loads(p.stdout)
        if not result["ok"] or not result["signed"]:
            raise ValueError("Expected a signed APK")
        return tandoor / result["apk"], result

    try:
        run(tandoor, [binary, "lock", APP, "--variant", "debug", *setup], env)
        apk, first = build(*setup)
        report = compare(source / APK, apk)
        report["warnings"] = len(first["warnings"])
        report["metadata_rewrite_warnings"] = sum(
            "Unexpected error during rewriting of Kotlin metadata" in w["message"] for w in first["warnings"])
        print(f"Tandoor warnings: {report['warnings']} including {report['metadata_rewrite_warnings']} Kotlin metadata rewrite warnings")
        baseline = report["tandoor"]["apk_sha256"]
        apk, warm = build("--offline")
        if warm["steps"] or sha(apk.read_bytes()) != baseline:
            raise ValueError("Offline rebuild reran work or changed the signed APK")
        report["warm_planned"] = warm["planned"]

        # Exercise shared raw resources through the app without changing the
        # separate Gradle-generated Android raw resource in res/raw.
        asset = tandoor / "app/shared/src/commonMain/composeResources/files/aboutlibraries.json"
        name = "assets/composeResources/org.jetbrains.kotlinconf.generated.resources/files/aboutlibraries.json"
        original = asset.read_bytes()
        asset.write_bytes(original + b"\n")
        apk, edited = build("--offline")
        with ZipFile(apk) as archive:
            if archive.read(name) != original + b"\n":
                raise ValueError("Shared asset edit did not reach the APK")
        report["edit_steps"] = [s["step"] for s in edited["steps"]]
        report["edit_sha256"] = sha(apk.read_bytes())
        if report["edit_sha256"] == baseline:
            raise ValueError("Expected APK to change after editing a shared asset")
        run(tandoor, [binary, "stop"], env)
        shutil.rmtree(tandoor / ".tandoor")
        apk, _ = build("--offline")
        if sha(apk.read_bytes()) != report["edit_sha256"]:
            raise ValueError("Incremental APK differs from a clean edited build")
        asset.write_bytes(original)
        apk, _ = build("--offline")
        if sha(apk.read_bytes()) != baseline:
            raise ValueError("Undo did not restore baseline APK")
        if export is not None:
            # Export only the restored, verified signed APK, never the edited build.
            with export.open("xb") as dest:
                dest.write(apk.read_bytes())
        print(f"Warm 0/{warm['planned']}, shared asset edit, clean build and undo checks passed")
        return report
    finally:
        run(tandoor, [binary, "stop"], env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="pinned kotlinconf-app with Gradle debug APK already built")
    parser.add_argument("--tandoor", type=Path, default=os.getenv("TANDOOR") or
                        Path(__file__).resolve().parents[1] / "target/release/tandoor")
    parser.add_argument("--offline", action="store_true", help="also require cached setup dependencies")
    parser.add_argument("--export-apk", type=Path, help="save the verified Tandoor APK to a new file")
    parser.add_argument("--out", type=Path, help="save APK digests and D8 helper differences as JSON")
    args = parser.parse_args()
    source = args.source.resolve()
    if not (source / APK).is_file():
        parser.error(f"missing prebuilt Gradle reference {source / APK}")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()
    if head != REVISION or subprocess.run(["git", "diff", "--quiet", REVISION, "--"], cwd=source).returncode:
        parser.error(f"expected an unchanged checkout of {REVISION}")
    env = dict(os.environ, TANDOOR_CACHE="off", TANDOOR_THREADS="2")
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        env.pop(key, None)
    if not env.get("JAVA_HOME") or not env.get("ANDROID_HOME"):
        parser.error("set JAVA_HOME to JDK 21 and ANDROID_HOME to an SDK with platform 37.2")
    env["PATH"] = os.pathsep.join([str(Path(env["JAVA_HOME"]) / "bin"), env["PATH"]])
    binary = str(args.tandoor.resolve())
    binary_hash = sha(Path(binary).read_bytes())
    with TemporaryDirectory(prefix="tandoor-kotlinconf-android-") as work:
        gradle, tandoor = prepare(source, Path(work).resolve())
        add_application(gradle, tandoor)
        report = check(source, tandoor, binary, env, args.offline, args.export_apk)
    if binary_hash != sha(Path(binary).read_bytes()):
        raise ValueError("Tandoor binary changed during verification")
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        report.update(revision=REVISION, tandoor_sha256=binary_hash)
        args.out.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
