"""Check flavor precedence, package filters, external signing and incremental outputs."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile, ZIP_STORED

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def run(command, variant, *flags, success=True):
    p = subprocess.run(["tandoor", command, "--variant", variant, "--json", "--once", *flags],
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
    (root / "tandoor.xdl").write_text((example / "tandoor.xdl").read_text().replace('"debug"', '"demoDebug"'))
    shutil.copytree(example / "gradle", root / "gradle")
    add("AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:name=".App"/></manifest>')
    add("java/test/tandoor/App.java", "package test.tandoor; public class App extends android.app.Application {}")
    for locale in ["", "-fr", "-de"]:
        add(f"res/values{locale}/strings.xml", f'<resources><string name="label">title{locale}</string></resources>')
    for name in ["assets/example.dat", "res/raw/entry.dat", "resources/data.dat"]:
        add(name, "abcd" * 400)
    for abi in ["arm64-v8a", "x86_64", "x86", "armeabi-v7a"]:
        add(f"jniLibs/{abi}/libdemo.so", "fixture")
    config = root / "app/tandoor.xdl"
    original = """androidApplication {
  namespace "test.tandoor"
  applicationId "test.tandoor"
  versionCode 1
  versionName "base"
  targetSdk 36
  resValues ["string/generated_label": "A & B < C", "integer/count": "12", "color/tint": "#ff1122"]
  flavors [
    demo: { dimension :tier, abiFilters ["x86_64"], resValues ["integer/count": "17", "color/tint": "#bbbbbb"], applicationId "test.demo", versionCode 17, versionName "demo", targetSdk 35, signing :debug },
    full: { dimension :tier }
  ]
  buildTypes [release: { abiFilters ["x86"], unsigned true, resValues ["color/tint": "#cccccc"], versionNameSuffix "-stable" }]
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

    with ZipFile(demo["apk"]) as archive:
        assert sorted(n.split("/")[1] for n in archive.namelist() if n.startswith("lib/")) == ["arm64-v8a", "x86", "x86_64"]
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
        assert "lib/x86/libdemo.so" in archive.namelist()
        assert "lib/x86_64/libdemo.so" not in archive.namelist()
        assert "lib/armeabi-v7a/libdemo.so" not in archive.namelist()
        entries = [e for e in archive.infolist() if e.filename.endswith(".dat")]
        assert len(entries) == 3 and all(e.compress_type == ZIP_STORED for e in entries)
    locales = subprocess.check_output([tools / "aapt2", "dump", "configurations", apk], text=True)
    assert "fr" in locales and "de" not in locales
    flags = ["--locked", "--offline"]
    # Changing just the Gradle property must relink the app and leave the
    # zero-valued compile stub alone. Restoring the default restores the APK.
    linked = apk.parent / "R-all.jar"
    stub = apk.parent / "R.jar"

    def label_field(jar):
        return subprocess.check_output(["javap", "-classpath", jar, "test.tandoor.R$string"], text=True)

    assert "public static int label;" in label_field(linked)
    original_ids = linked.read_bytes(), stub.read_bytes(), apk.read_bytes()
    properties = root / "gradle.properties"
    properties.write_text("android.nonFinalResIds=false\n")
    run("build", "fullRelease", *flags)
    assert "public static final int label;" in label_field(linked)
    assert stub.read_bytes() == original_ids[1] and "public static int label;" in label_field(stub)
    properties.write_text("android.nonFinalResIds=invalid\n")
    assert "android.nonFinalResIds" in str(run("build", "fullRelease", *flags, success=False))
    properties.write_text("android.nonFinalResIds=TRUE\n")
    run("build", "fullRelease", *flags)
    properties.unlink()
    assert original_ids == (linked.read_bytes(), stub.read_bytes(), apk.read_bytes())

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
    shutil.rmtree(root / ".tandoor")
    run("build", "fullRelease", *flags)
    run("build", "fullRelease", "--bundle", *flags)
    assert expected == (apk.read_bytes(), bundle.read_bytes())

    # Exercise the NDK when installed. Compare each file with the tool output,
    # including a library whose symbols the project explicitly keeps.
    toolchains = sorted((tools.parents[1] / "ndk").glob("*/toolchains/llvm/prebuilt/*/bin/clang"))
    if toolchains:
        clang = toolchains[-1]
        ndk = clang.parents[5].name
        jni = root / "app/src/main/jniLibs/arm64-v8a"
        lib = jni / "libdemo.so"
        subprocess.run([clang, "--target=aarch64-linux-android24", "-fPIC", "-shared", "-g", "-x", "c",
                        "-", "-o", lib], input=b"int example(int x) { return 3 * x; }", check=True)
        intact = lib.read_bytes()
        (jni / "libkeep.so").write_bytes(intact)
        stripped = root / "stripped.so"
        subprocess.run([clang.with_name("llvm-strip"), "--strip-unneeded", lib, "-o", stripped], check=True)
        native = original.replace('nativeLibraries {', f'nativeLibraries {{ ndk "{ndk}", keepDebugSymbols ["**/libkeep.so"],')
        config.write_text(native)
        output = run("build", "fullRelease", *flags)
        archive = Path(output["nativeSymbols"])
        assert lib.read_bytes() == intact != stripped.read_bytes()
        with ZipFile(apk) as contents:
            assert contents.read("lib/arm64-v8a/libkeep.so") == intact
            assert contents.read("lib/arm64-v8a/libdemo.so") == stripped.read_bytes()
        for level, arg, ext in [("SYMBOL_TABLE", "--strip-debug", "sym"), ("FULL", "--only-keep-debug", "dbg")]:
            config.write_text(native.replace("unsigned true", f'unsigned true, debugSymbolLevel "{level}"'))
            expected = root / "symbols"
            subprocess.run([clang.with_name("llvm-objcopy"), arg, lib, expected], check=True)
            file = f"arm64-v8a/libdemo.so.{ext}"
            run("build", "fullRelease", *flags)
            with ZipFile(archive) as contents:
                assert contents.namelist() == [file] and contents.read(file) == expected.read_bytes()
            run("build", "fullRelease", "--bundle", *flags)
            with ZipFile(bundle) as contents:
                assert contents.read("BUNDLE-METADATA/com.android.tools.build.debugsymbols/" + file) == expected.read_bytes()
        archive.unlink()
        run("build", "fullRelease", *flags)
        after = apk.read_bytes(), archive.read_bytes(), bundle.read_bytes()
        config.write_text(native.replace("unsigned true", 'unsigned true, debugSymbolLevel "NONE"'))
        assert "nativeSymbols" not in run("build", "fullRelease", *flags) and not archive.exists()
        config.write_text(native.replace(ndk, "999.0.0"))
        for _ in range(2):
            missing = run("build", "fullRelease", *flags)
            assert "ndk;999.0.0" in str(missing["warnings"])
            with ZipFile(apk) as contents:
                assert contents.read("lib/arm64-v8a/libdemo.so") == intact
        config.write_text(native.replace("unsigned true", 'unsigned true, debugSymbolLevel "FULL"'))
        shutil.rmtree(root / ".tandoor")
        run("build", "fullRelease", *flags)
        run("build", "fullRelease", "--bundle", *flags)
        assert after == (apk.read_bytes(), archive.read_bytes(), bundle.read_bytes())

    # Switching the Android plugin changes the whole tool set and packaged metadata.
    config.write_text(original)
    add("baseline-prof.txt", "Ltest/tandoor/App;\n")
    sidecars = [apk.parent / "profile" / api / apk.with_suffix(".dm").name for api in ("28", "31")]
    project = root / "tandoor.xdl"
    before = project.read_text()
    for version in ("9.3.2", "9.5.3"):
        if version == "9.5.3":
            project.write_text(before.replace("tools {", 'tools { androidPlugin "9.5.3",'))
            assert "tandoor.lock" in str(run("build", "fullRelease", *flags, success=False))
        run("build", "fullRelease")
        run("build", "fullRelease", "--bundle", *flags)
        lock = (root / "tandoor.lock").read_text()
        for artifact in ("builder", "gradle", "aapt2"):
            assert f"com.android.tools.build:{artifact}:{version}" in lock, artifact
        assert f"manifest-merger:32.{version[2:]}" in lock
        with ZipFile(apk) as a, ZipFile(bundle) as b:
            metadata = a.read("META-INF/com/android/build/gradle/app-metadata.properties")
            assert f"androidGradlePluginVersion={version}\n".encode() in metadata
            assert metadata == b.read("BUNDLE-METADATA/com.android.tools.build.gradle/app-metadata.properties")
            for name in ("baseline.prof", "baseline.profm"):
                profile = a.read("assets/dexopt/" + name)
                assert profile and profile == b.read("BUNDLE-METADATA/com.android.tools.build.profiles/" + name)
            for dm, format_id in zip(sidecars, (b"010", b"015")):
                with ZipFile(dm) as metadata:
                    assert metadata.namelist() == ["primary.prof", "primary.profm"]
                    assert metadata.read("primary.prof").startswith(b"pro\0" + format_id + b"\0")
                    if format_id == b"010":
                        assert metadata.read("primary.prof") == a.read("assets/dexopt/baseline.prof")
                    assert metadata.read("primary.profm") == a.read("assets/dexopt/baseline.profm")
    switched = [p.read_bytes() for p in (apk, bundle, *sidecars)]
    sidecars[1].unlink()
    run("build", "fullRelease", *flags)
    assert sidecars[1].read_bytes() == switched[-1]
    shutil.rmtree(root / ".tandoor")
    run("build", "fullRelease", *flags)
    run("build", "fullRelease", "--bundle", *flags)
    assert switched == [p.read_bytes() for p in (apk, bundle, *sidecars)]
    (root / "app/src/main/baseline-prof.txt").unlink()
    run("build", "fullRelease", *flags)
    assert not any(p.exists() for p in sidecars)
    with ZipFile(apk) as a:
        assert "assets/dexopt/baseline.prof" not in a.namelist()

    # Only the selected library profiles contribute install rules. An app
    # startup profile by itself affects dex layout only.
    add("baselineProfiles/startup-prof.txt", "Ltest/tandoor/App;\n")
    library = root / "shared"
    library.mkdir()
    (library / "tandoor.xdl").write_text('androidLibrary { namespace "test.shared" }\n')
    config.write_text(original.replace("  variants [", "  dependencies { implementation [:projects.shared] }\n  variants ["))

    def rule(source, text):
        path = library / "src" / source / "baselineProfiles/rules.txt"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    rule("debug", "Ltest/tandoor/App;\n")
    run("build", "fullRelease")
    assert not any(p.exists() for p in sidecars)
    selected = rule("release", "Ltest/tandoor/App;\n")
    run("build", "fullRelease", *flags)
    first = [p.read_bytes() for p in (apk, *sidecars)]
    selected.write_text("HSPLtest/tandoor/App;-><init>()V\n")
    run("build", "fullRelease", *flags)
    changed = [p.read_bytes() for p in (apk, *sidecars)]
    assert all(a != b for a, b in zip(first, changed))
    shutil.rmtree(root / ".tandoor")
    run("build", "fullRelease", *flags)
    assert changed == [p.read_bytes() for p in (apk, *sidecars)]
    selected.unlink()
    run("build", "fullRelease", *flags)
    assert not any(p.exists() for p in sidecars)
    project.write_text(before.replace("tools {", 'tools { androidPlugin "99.0.0",'))
    assert "unsupported Android plugin" in str(run("build", "fullRelease", *flags, success=False))
