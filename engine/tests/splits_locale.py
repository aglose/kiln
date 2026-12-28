"""End-to-end verification of APK ABI splits and generateLocaleConfig in Tandoor and Gradle import."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def find_tandoor():
    found = shutil.which("tandoor")
    if found:
        return found
    engine = Path(__file__).resolve().parents[1]
    for profile in ("release", "debug"):
        cand = engine / "target" / profile / "tandoor"
        if cand.is_file():
            return str(cand)
    raise RuntimeError("tandoor binary not found in PATH or engine/target/{release,debug}")


def find_android_home():
    for var in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        val = os.environ.get(var)
        if val and Path(val).is_dir():
            return Path(val)
    mac = Path.home() / "Library/Android/sdk"
    if mac.is_dir():
        return mac
    raise RuntimeError("Android SDK not found; set ANDROID_HOME")


def find_gradle(explicit):
    if explicit:
        return explicit.resolve()
    dists = Path.home() / ".gradle/wrapper/dists"
    if dists.is_dir():
        for cand in sorted(dists.glob("gradle-9.9.4-*/**/bin/gradle")):
            if cand.is_file():
                return cand
    found = shutil.which("gradle")
    return Path(found) if found else None


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def tandoor_run(tandoor_bin, root, *args, env=None, ok=True):
    merged = dict(os.environ)
    merged.setdefault("ANDROID_HOME", str(find_android_home()))
    if env:
        merged.update(env)
    p = subprocess.run(
        [tandoor_bin, *args, "--json"],
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=merged,
    )
    assert p.stdout.strip(), f"empty stdout (rc={p.returncode}): {p.stderr}"
    report = json.loads(p.stdout)
    assert (p.returncode == 0) == report["ok"] == ok, (p.returncode, report, p.stderr)
    return report


def parse_locale_xmltree(aapt2, apk: Path, xml_file: str):
    tree = subprocess.check_output(
        [str(aapt2), "dump", "xmltree", "--file", xml_file, str(apk)],
        text=True,
    )
    default_match = re.search(r'defaultLocale\([^)]+\)="([^"]+)"', tree)
    locales = re.findall(r'name\([^)]+\)="([^"]+)"', tree)
    return (default_match.group(1) if default_match else None, locales)


def version_code(aapt2, apk):
    text = subprocess.check_output([str(aapt2), "dump", "badging", str(apk)], text=True)
    return int(re.search(r"versionCode='(\d+)'", text)[1])


def check_apk_valid(tools: Path, apk: Path, signed: bool):
    if signed:
        subprocess.run([str(tools / "apksigner"), "verify", str(apk)], check=True, stdout=subprocess.DEVNULL)
    else:
        assert subprocess.run([str(tools / "apksigner"), "verify", str(apk)], capture_output=True).returncode != 0
    subprocess.run([str(tools / "zipalign"), "-c", "-P", "16", "4", str(apk)], check=True)


def check_engine(tandoor_bin: str):
    sdk = find_android_home()
    tools = sdk / "build-tools/36.0.0"
    aapt2 = tools / "aapt2"
    example = Path(__file__).resolve().parents[1] / "example"

    with TemporaryDirectory() as directory:
        root = Path(directory) / "example"
        shutil.copytree(example, root, ignore=shutil.ignore_patterns(".tandoor"))
        app_xdl = root / "app/tandoor.xdl"
        orig_app_xdl = app_xdl.read_text(encoding="utf-8")
        app_manifest = root / "app/src/main/AndroidManifest.xml"
        orig_manifest = app_manifest.read_text(encoding="utf-8")

        # Add native libraries across all 4 ABIs in both :app and :greeting.
        for abi in ("arm64-v8a", "armeabi-v7a", "x86", "x86_64"):
            p = root / f"app/src/main/jniLibs/{abi}/libapp.so"
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes((f"app-native-{abi}-" * 64).encode())
            g = root / f"greeting/src/main/jniLibs/{abi}/libgreet.so"
            g.parent.mkdir(parents=True, exist_ok=True)
            g.write_bytes((f"greet-native-{abi}-" * 64).encode())

        # Add multi-locale resources (including BCP-47, region, non-locale qualifiers, empty folder, and library locale).
        def write_res(rel, text):
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(text, encoding="utf-8")

        write_res("app/src/main/res/resources.properties", "unqualifiedResLocale=en-US\n")
        write_res("app/src/main/res/values-fr/strings.xml", '<resources><string name="hi">Bonjour</string></resources>\n')
        write_res("app/src/main/res/values-pt-rBR/strings.xml", '<resources><string name="hi">Ola</string></resources>\n')
        write_res("app/src/main/res/values-b+sr+Latn/strings.xml", '<resources><string name="hi">Zdravo</string></resources>\n')
        write_res("app/src/main/res/values-night/strings.xml", '<resources><string name="hi">Night</string></resources>\n')
        write_res("app/src/main/res/values-car/strings.xml", '<resources><string name="hi">Car</string></resources>\n')
        (root / "app/src/main/res/values-vo").mkdir(parents=True, exist_ok=True)  # intentionally empty
        write_res("greeting/src/main/res/values-de/strings.xml", '<resources><string name="lib_hi">Hallo</string></resources>\n')

        def set_app_extra(extra: str):
            body = orig_app_xdl.rstrip()
            assert body.endswith("}")
            app_xdl.write_text(body[:-1] + "\n" + extra + "\n}\n", encoding="utf-8")

        # 1. Build with ABI splits + universalApk + generateLocaleConfig.
        set_app_extra("""
  splits {
    abi {
      enable true
      include ["x86_64", "arm64-v8a"]
      universalApk true
      versionCodeOffsets ["arm64-v8a": 2, "x86_64": 4]
    }
  }
  packaging {
    generateLocaleConfig true
  }
""")
        cold = tandoor_run(tandoor_bin, root, "build", "--once", "--locked")
        assert any(s["step"] == ":app locale config" for s in cold["steps"]), cold["steps"]
        out_dir = Path(cold["apk"]).parent
        assert Path(cold["apk"]).name == "app-universal-debug.apk"
        apk_arm64 = out_dir / "app-arm64-v8a-debug.apk"
        apk_x86_64 = out_dir / "app-x86_64-debug.apk"
        apk_univ = out_dir / "app-universal-debug.apk"
        assert sorted(p.name for p in out_dir.glob("*.apk")) == [
            "app-arm64-v8a-debug.apk",
            "app-universal-debug.apk",
            "app-x86_64-debug.apk",
        ]

        expected_abis = {
            apk_arm64: ["arm64-v8a"],
            apk_x86_64: ["x86_64"],
            apk_univ: ["arm64-v8a", "armeabi-v7a", "x86", "x86_64"],
        }
        for apk, abis in expected_abis.items():
            check_apk_valid(tools, apk, signed=True)
            assert version_code(aapt2, apk) == {apk_arm64: 3, apk_x86_64: 5, apk_univ: 1}[apk]
            with ZipFile(apk) as z:
                actual_libs = sorted(n for n in z.namelist() if n.startswith("lib/"))
                actual_abis = sorted({n.split("/")[1] for n in actual_libs})
                assert actual_abis == abis, (apk.name, actual_abis, actual_libs)
                for abi in abis:
                    assert f"lib/{abi}/libapp.so" in actual_libs, (apk.name, actual_libs)
                    assert f"lib/{abi}/libgreet.so" in actual_libs, (apk.name, actual_libs)
                    assert f"lib/{abi}/libandroidx.graphics.path.so" in actual_libs, (apk.name, actual_libs)
                assert "res/xml/_generated_res_locale_config.xml" in z.namelist()
                assert "res/xml-v35/_generated_res_locale_config.xml" in z.namelist()
            manifest_tree = subprocess.check_output(
                [str(aapt2), "dump", "xmltree", "--file", "AndroidManifest.xml", str(apk)],
                text=True,
            )
            assert "android:localeConfig(" in manifest_tree, manifest_tree
            default_loc, locs = parse_locale_xmltree(aapt2, apk, "res/xml/_generated_res_locale_config.xml")
            assert default_loc == "en-US", default_loc
            assert locs[0] == "en-US" and locs[1:] == sorted(locs[1:]), locs
            for expected_loc in ("en-US", "de", "fr", "pt-BR", "sr-Latn", "es"):
                assert expected_loc in locs, (expected_loc, locs)
            for excluded_loc in ("night", "car", "vo"):
                assert excluded_loc not in locs, (excluded_loc, locs)
            v35_default, v35_locs = parse_locale_xmltree(aapt2, apk, "res/xml-v35/_generated_res_locale_config.xml")
            assert v35_default is None and v35_locs == locs, (v35_default, v35_locs)

        baseline_hashes = {p.name: sha256(p) for p in (apk_arm64, apk_x86_64, apk_univ)}

        # 2. Warm rebuild runs 0 steps and preserves all 3 APKs byte-for-byte.
        warm = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert not warm["steps"], warm["steps"]
        assert {p.name: sha256(p) for p in (apk_arm64, apk_x86_64, apk_univ)} == baseline_hashes

        # Changing one offset only repackages APKs. Unaffected files retain their bytes.
        with_offsets = app_xdl.read_text()
        app_xdl.write_text(with_offsets.replace('"arm64-v8a": 2', '"arm64-v8a": 8'))
        changed = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in changed["steps"]] == [":app apk"], changed["steps"]
        assert version_code(aapt2, apk_arm64) == 9
        assert all(sha256(p) == baseline_hashes[p.name] for p in (apk_univ, apk_x86_64))
        clean = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline",
                         env={"TANDOOR_OUT": str(Path(directory) / "clean-offset")})
        assert {p.name: sha256(p) for p in Path(clean["apk"]).parent.glob("*.apk")} == {
            p.name: sha256(p) for p in out_dir.glob("*.apk")}
        app_xdl.write_text(with_offsets)
        tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert {p.name: sha256(p) for p in out_dir.glob("*.apk")} == baseline_hashes

        # 3. Edit an arm64-v8a native library -> matches clean build byte-for-byte across all 3 APKs.
        arm_so = root / "app/src/main/jniLibs/arm64-v8a/libapp.so"
        orig_arm_so = arm_so.read_bytes()
        arm_so.write_bytes(b"updated-arm64-binary" * 64)
        edited = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert [s["step"] for s in edited["steps"]] == [":app apk"], edited["steps"]
        edited_hashes = {p.name: sha256(p) for p in (apk_arm64, apk_x86_64, apk_univ)}
        assert edited_hashes["app-arm64-v8a-debug.apk"] != baseline_hashes["app-arm64-v8a-debug.apk"]
        assert edited_hashes["app-universal-debug.apk"] != baseline_hashes["app-universal-debug.apk"]
        assert edited_hashes["app-x86_64-debug.apk"] == baseline_hashes["app-x86_64-debug.apk"]

        clean_out_1 = Path(directory) / "clean-1"
        clean_1 = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline", env={"TANDOOR_OUT": str(clean_out_1)})
        clean_dir_1 = Path(clean_1["apk"]).parent
        assert {p.name: sha256(p) for p in clean_dir_1.glob("*.apk")} == edited_hashes

        # Revert native library edit -> restores exact baseline checksums.
        arm_so.write_bytes(orig_arm_so)
        tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert {p.name: sha256(p) for p in (apk_arm64, apk_x86_64, apk_univ)} == baseline_hashes

        # 4. Incremental library locale addition -> only resources + locale config + link + apk run; matches clean build byte-for-byte.
        write_res("greeting/src/main/res/values-b+eo/strings.xml", '<resources><string name="lib_hi">Saluton</string></resources>\n')
        loc_edit = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        step_names = [s["step"] for s in loc_edit["steps"]]
        assert ":app locale config" in step_names and ":app kotlin" not in step_names, step_names
        _, locs_after = parse_locale_xmltree(aapt2, apk_arm64, "res/xml/_generated_res_locale_config.xml")
        assert "eo" in locs_after and locs_after[0] == "en-US", locs_after

        # 5. Edit resources.properties defaultLocale -> updates generated XML and matches clean build byte-for-byte.
        write_res("app/src/main/res/resources.properties", "unqualifiedResLocale=en-GB\n")
        prop_edit = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert ":app locale config" in [s["step"] for s in prop_edit["steps"]]
        d_loc, locs_gb = parse_locale_xmltree(aapt2, apk_univ, "res/xml/_generated_res_locale_config.xml")
        assert d_loc == "en-GB" and locs_gb[0] == "en-GB" and "eo" in locs_gb, (d_loc, locs_gb)

        clean_out_2 = Path(directory) / "clean-2"
        clean_2 = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline", env={"TANDOOR_OUT": str(clean_out_2)})
        clean_dir_2 = Path(clean_2["apk"]).parent
        assert {p.name: sha256(p) for p in out_dir.glob("*.apk")} == {p.name: sha256(p) for p in clean_dir_2.glob("*.apk")}

        # 6. localeFilters interacts with generateLocaleConfig (keeps defaultLocale + filtered locales only).
        set_app_extra("""
  splits {
    abi {
      enable true
      exclude ["x86"]
      universalApk false
    }
  }
  packaging {
    locales ["fr", "de"]
    generateLocaleConfig true
  }
""")
        no_univ = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert Path(no_univ["apk"]).name == "app-arm64-v8a-debug.apk"
        # Stale universal APK was cleaned up; default 4 ABIs minus x86 leaves 3 split APKs.
        assert sorted(p.name for p in out_dir.glob("*.apk")) == [
            "app-arm64-v8a-debug.apk",
            "app-armeabi-v7a-debug.apk",
            "app-x86_64-debug.apk",
        ]
        d_loc, locs_filt = parse_locale_xmltree(aapt2, out_dir / "app-arm64-v8a-debug.apk", "res/xml/_generated_res_locale_config.xml")
        assert d_loc == "en-GB" and locs_filt == ["en-GB", "de", "fr"], (d_loc, locs_filt)

        # 7. Unsigned minified + shrunk release build with ABI splits + --bundle produces split APKs and a single AAB with all ABIs.
        rel_xdl = orig_app_xdl.replace(
            "signing :debug // so that anyone can try it; an app for users needs its own key",
            "unsigned true",
        ).rstrip()
        assert rel_xdl.endswith("}")
        app_xdl.write_text(rel_xdl[:-1] + """
  splits {
    abi {
      enable true
      include ["arm64-v8a", "x86_64"]
      universalApk true
      versionCodeOffsets ["arm64-v8a": 2, "x86_64": 4]
    }
  }
  packaging {
    generateLocaleConfig true
  }
}
""", encoding="utf-8")
        rel = tandoor_run(tandoor_bin, root, "build", "--variant", "release", "--once")
        rel_dir = Path(rel["apk"]).parent
        assert not rel["signed"] and Path(rel["apk"]).name == "app-universal-release-unsigned.apk"
        assert sorted(p.name for p in rel_dir.glob("*.apk")) == [
            "app-arm64-v8a-release-unsigned.apk",
            "app-universal-release-unsigned.apk",
            "app-x86_64-release-unsigned.apk",
        ]
        for apk in rel_dir.glob("*.apk"):
            check_apk_valid(tools, apk, signed=False)
            assert version_code(aapt2, apk) == (3 if "arm64" in apk.name else 5 if "x86" in apk.name else 1)
            # Even with R8 shrinkResources + path shortening, AndroidManifest.xml retains android:localeConfig.
            m_tree = subprocess.check_output(
                [str(aapt2), "dump", "xmltree", "--file", "AndroidManifest.xml", str(apk)],
                text=True,
            )
            assert "android:localeConfig(" in m_tree, m_tree
        aab = tandoor_run(tandoor_bin, root, "build", "--variant", "release", "--bundle", "--once", "--locked", "--offline")
        with ZipFile(aab["bundle"]) as z:
            bundle_libs = sorted(n for n in z.namelist() if n.startswith("base/lib/"))
            assert sorted({n.split("/")[2] for n in bundle_libs}) == ["arm64-v8a", "armeabi-v7a", "x86", "x86_64"], bundle_libs
            assert "base/res/xml/_generated_res_locale_config.xml" in z.namelist()

        release_offsets = app_xdl.read_text()
        app_xdl.write_text(release_offsets.replace('"arm64-v8a": 2', '"arm64-v8a": 7'))
        bundle_again = tandoor_run(tandoor_bin, root, "build", "--variant", "release", "--bundle", "--once", "--locked", "--offline")
        assert not bundle_again["steps"], bundle_again["steps"]

        # 8. Refusal checks: missing resources.properties, conflicting defaultLocale, duplicate manifest android:localeConfig.
        (root / "app/src/main/res/resources.properties").unlink()
        missing = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline", ok=False)
        assert "resources.properties" in json.dumps(missing), missing

        write_res("app/src/main/res/resources.properties", "unqualifiedResLocale=en-US\n")
        set_app_extra('  packaging { generateLocaleConfig true, defaultLocale "fr" }')
        conflict = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline", ok=False)
        assert "conflicting defaultLocale" in json.dumps(conflict), conflict

        set_app_extra('  packaging { generateLocaleConfig true }')
        write_res("app/src/main/res/xml/manual_locales.xml", '<locale-config xmlns:android="http://schemas.android.com/apk/res/android"/>\n')
        app_manifest.write_text(orig_manifest.replace("<application", '<application android:localeConfig="@xml/manual_locales"'), encoding="utf-8")
        dup_attr = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline", ok=False)
        assert not dup_attr["ok"]
        app_manifest.write_text(orig_manifest, encoding="utf-8")
        (root / "app/src/main/res/xml/manual_locales.xml").unlink()

        # 9. Disabling splits and generateLocaleConfig cleans stale APKs and removes localeConfig cleanly.
        app_xdl.write_text(orig_app_xdl, encoding="utf-8")
        plain = tandoor_run(tandoor_bin, root, "build", "--once", "--locked", "--offline")
        assert sorted(p.name for p in out_dir.glob("*.apk")) == ["app-debug.apk"]
        with ZipFile(plain["apk"]) as z:
            assert "res/xml/_generated_res_locale_config.xml" not in z.namelist()
        manifest_tree = subprocess.check_output(
            [str(aapt2), "dump", "xmltree", "--file", "AndroidManifest.xml", plain["apk"]],
            text=True,
        )
        assert "android:localeConfig(" not in manifest_tree

    print("Engine ABI splits + generateLocaleConfig checks passed (cold, warm, edits, clean parity, release/bundle, refusals, cleanup)")


def check_density(tandoor_bin):
    # Density splits were removed in AGP 9. Use the last 8.x DSL for the reference APKs.
    gradle = next((Path.home() / ".gradle/wrapper/dists").glob("gradle-9.4.1-*/**/bin/gradle"), None)
    sdk = find_android_home()
    aapt = sdk / "build-tools/36.0.0/aapt2"
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        def write(name, text):
            file = root / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(text)
        write("tandoor.xdl", 'project { name "density", defaultVariant "debug", tools { kotlin "2.3.0" } }')
        app = """androidApplication {
  namespace "ex.app"
  applicationId "ex.app"
  versionCode 2
  versionName "1.0"
  minSdk 24
  targetSdk 24
  compileSdk 36
  java 17
  buildTypes [debug: { pseudoLocalesEnabled true }]
  splits {
    density {
      enable true
      include ["hdpi", "xxhdpi", "mdpi"]
      exclude ["hdpi"]
      compatibleScreens ["small", "normal", "large", "xlarge"]
      versionCodeOffsets ["mdpi": 3]
      versionNames ["xxhdpi": "2.0 & test"]
    }
  }
}"""
        write("app/tandoor.xdl", app)
        write("app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        write("app/src/main/res/values/s.xml", '<resources><string name="greeting">Hello</string></resources>')
        for d in ["mdpi", "hdpi", "xxhdpi"]:
            write(f"app/src/main/res/drawable-{d}/mark.xml", '<shape xmlns:android="http://schemas.android.com/apk/res/android" android:shape="oval"/>')
        def build():
            return Path(tandoor_run(tandoor_bin, root, "build", "--once")["apk"]).parent
        out = build()
        def hashes():
            return {f.name: sha256(f) for f in out.glob("*.apk")}
        def dump(path, *what):
            return subprocess.check_output([aapt, "dump", *what, path], text=True)
        baseline = hashes()
        assert sorted(baseline) == ["app-mdpi-debug.apk", "app-universal-debug.apk", "app-xxhdpi-debug.apk"]
        for name in baseline:
            apk = out / name
            check_apk_valid(aapt.parent, apk, True)
            assert version_code(aapt, apk) == (5 if "mdpi" in name else 2)
            configs = set(dump(apk, "configurations").split())
            assert {"en-rXA", "ar-rXB"} <= configs, configs
            sizes = dump(apk, "xmltree", "--file", "AndroidManifest.xml").count("android:screenSize")
            assert sizes == (0 if "universal" in name else 4)
            densities = {"mdpi", "hdpi", "xxhdpi"}
            assert configs & densities == (densities if "universal" in name else {name.split("-")[1]}), configs
        assert "versionName='2.0 & test'" in dump(out / "app-xxhdpi-debug.apk", "badging")
        if gradle:
            write("settings.gradle", 'dependencyResolutionManagement { repositories { google(); mavenCentral() } }\ninclude ":app"')
            write("build.gradle", """buildscript {
    repositories { google(); mavenCentral() }
    dependencies { classpath "com.android.tools.build:gradle:8.13.2" }
}""")
            write("app/build.gradle", """plugins { id "com.android.application" }
android {
    namespace "ex.app"
    compileSdk 36
    defaultConfig { minSdk 24; versionCode 2; versionName "1.0" }
    buildTypes.debug.pseudoLocalesEnabled = true
    splits.density {
        enable = true
        reset()
        include "mdpi", "xxhdpi"
        compatibleScreens "small", "normal", "large", "xlarge"
    }
}
androidComponents.onVariants(androidComponents.selector().all()) { variant ->
    variant.outputs.each { output ->
        def d = output.filters.find { it.filterType.name() == "DENSITY" }?.identifier
        if (d == "mdpi") output.versionCode.set(5)
        if (d == "xxhdpi") output.versionName.set("2.0 & test")
    }
}
""")
            init = Path(__file__).resolve().parents[1] / "import/model.init.gradle"
            model = root / "model.json"
            subprocess.run([gradle, "tandoorModel", "assembleDebug", "-q", "--no-configuration-cache", "-I", init], cwd=root,
                           env=dict(os.environ, ANDROID_HOME=str(sdk), TANDOOR_MODEL=str(model), TANDOOR_VARIANT="debug"), check=True)
            module = next(m for m in json.loads(model.read_text())["modules"] if m["path"] == ":app")
            assert not module["effective"].get("abiSplitUnsupported"), module["effective"]
            assert module["android"]["splits"]["density"] == {
                "enable": True, "include": ["mdpi", "xxhdpi"], "universalApk": True,
                "compatibleScreens": ["small", "normal", "large", "xlarge"],
                "versionCodeOffsets": {"mdpi": 3}, "versionNames": {"xxhdpi": "2.0 & test"},
            }
            theirs = root / "app/build/outputs/apk/debug"
            assert sorted(baseline) == sorted(f.name for f in theirs.glob("*.apk"))
            for name in baseline:
                assert version_code(aapt, theirs / name) == version_code(aapt, out / name)
                assert dump(theirs / name, "configurations") == dump(out / name, "configurations")
                def screens(path):
                    return [line.strip() for line in dump(path, "xmltree", "--file", "AndroidManifest.xml").splitlines()
                            if "android:screen" in line or "android:versionName" in line]
                assert screens(theirs / name) == screens(out / name), (name, screens(theirs / name), screens(out / name))
                with ZipFile(theirs / name) as gz, ZipFile(out / name) as kz:
                    assert gz.read("resources.arsc") == kz.read("resources.arsc"), name
            print("Gradle 9.4.1 / AGP 8.13.2 density APK parity passed")
        else:
            print("Skipping live AGP 8.13.2 density parity (Gradle 9.4.1 unavailable)")
        write("app/tandoor.xdl", app.replace("pseudoLocalesEnabled true", "pseudoLocalesEnabled false")
              .replace("enable true", "enable true, universalApk false").replace("2.0 & test", "edited"))
        build()
        edited = hashes()
        assert "app-universal-debug.apk" not in edited and not (out / "apk-state-universal").exists()
        assert "en-rXA" not in dump(out / "app-mdpi-debug.apk", "configurations")
        shutil.rmtree(root / ".tandoor")
        build()
        assert hashes() == edited
        write("app/tandoor.xdl", app)
        build()
        assert hashes() == baseline
        combined = app.replace("    density {", """    abi {
      enable true
      include ["x86_64"]
      versionCodeOffsets ["x86_64": 10]
      versionNames ["x86_64": "abi-version"]
    }
    density {""")
        write("app/tandoor.xdl", combined)
        build()
        assert sorted(hashes()) == ["app-mdpiX86_64-debug.apk", "app-x86_64-debug.apk", "app-xxhdpiX86_64-debug.apk"]
        assert version_code(aapt, out / "app-mdpiX86_64-debug.apk") == 15
        assert "versionName='abi-version'" in dump(out / "app-mdpiX86_64-debug.apk", "badging")
        assert "versionName='2.0 & test'" in dump(out / "app-xxhdpiX86_64-debug.apk", "badging")
        assert not (out / "apk-splits/mdpi").exists()
        print("Density APKs, compatible screens, pseudo-locales and clean parity passed")


def check_gradle_parity(tandoor_bin: str, gradle_bin: Path):
    sdk = find_android_home()
    aapt2 = sdk / "build-tools/36.0.0/aapt2"
    init_script = Path(__file__).resolve().parents[1] / "import/model.init.gradle"
    env = dict(os.environ, ANDROID_HOME=str(sdk))

    with TemporaryDirectory() as directory:
        root = Path(directory) / "parity"
        root.mkdir()
        (root / "settings.gradle").write_text(
            'dependencyResolutionManagement { repositories { google(); mavenCentral() } }\n'
            'rootProject.name = "splits-locale-parity"\n'
            'include ":app", ":lib"\n',
            encoding="utf-8",
        )
        (root / "build.gradle").write_text(
            'buildscript {\n'
            '    repositories { google(); mavenCentral() }\n'
            '    dependencies {\n'
            '        classpath "com.android.tools.build:gradle:9.3.2"\n'
            '        classpath "org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.0"\n'
            '    }\n'
            '}\n',
            encoding="utf-8",
        )
        (root / "gradle.properties").write_text("org.gradle.jvmargs=-Xmx2g\n", encoding="utf-8")

        def w(rel, data):
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            if isinstance(data, bytes):
                p.write_bytes(data)
            else:
                p.write_text(data, encoding="utf-8")

        w("app/src/main/AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:label="Parity"/></manifest>\n')
        w("app/src/main/java/ex/app/Main.kt", "package ex.app\nclass Main { fun v() = ex.lib.Lib.x() }\n")
        w("app/src/main/res/resources.properties", "unqualifiedResLocale=en-US\n")
        w("app/src/main/res/values/strings.xml", '<resources><string name="a">en</string></resources>\n')
        w("app/src/main/res/values-fr/strings.xml", '<resources><string name="a">fr</string></resources>\n')
        w("app/src/main/res/values-pt-rBR/strings.xml", '<resources><string name="a">pt</string></resources>\n')
        w("app/src/main/res/values-b+sr+Latn/strings.xml", '<resources><string name="a">sr</string></resources>\n')
        w("app/src/main/res/values-night/strings.xml", '<resources><string name="a">night</string></resources>\n')
        w("app/src/main/res/values-car/strings.xml", '<resources><string name="a">car</string></resources>\n')
        for abi in ("arm64-v8a", "armeabi-v7a", "x86_64"):
            w(f"app/src/main/jniLibs/{abi}/libfoo.so", (f"foo-{abi}-" * 32).encode())

        w("lib/src/main/AndroidManifest.xml", "<manifest/>\n")
        w("lib/src/main/java/ex/lib/Lib.kt", 'package ex.lib\nobject Lib { fun x() = "ok" }\n')
        w("lib/src/main/res/values-de/strings.xml", '<resources><string name="b">de</string></resources>\n')
        w("lib/build.gradle", """\
plugins {
    id "com.android.library"
}
android {
    namespace "ex.lib"
    compileSdk 36
    defaultConfig { minSdk 24 }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
}
""")
        app_gradle = """\
plugins {
    id "com.android.application"
}
android {
    namespace "ex.app"
    compileSdk 36
    defaultConfig {
        applicationId "ex.app"
        // Like Element X, restrict the universal APK to the same ABIs as the splits.
        ndk { abiFilters "x86_64", "arm64-v8a" }
        minSdk 24
        targetSdk 36
        versionCode 1234
        versionName "1.0"
    }
    compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }
    androidResources { generateLocaleConfig = true }
    buildTypes.debug.pseudoLocalesEnabled = true
    splits {
        abi {
            enable = true
            reset()
            include "arm64-v8a", "x86_64"
            universalApk = true
        }
    }
}
androidComponents.onVariants(androidComponents.selector().all()) { v ->
    v.outputs.each { o ->
        def offsets = ["arm64-v8a": 2, "x86_64": 4]
        if (!o.filters.empty) o.versionName.set("1.0-" + o.filters.first().identifier)
        o.versionCode.set(o.versionCode.get() * 10 + (o.filters.empty ? 0 : offsets[o.filters.first().identifier]))
    }
}
dependencies { implementation project(":lib") }
"""
        w("app/build.gradle", app_gradle)

        # Build with Gradle 9.9.4 + emit tandoorModel in one invocation.
        model_path = root / "model.json"
        subprocess.run(
            [str(gradle_bin), "tandoorModel", "assembleDebug", "-q", "--no-daemon", "--no-configuration-cache", "-I", str(init_script)],
            cwd=root,
            env=dict(env, TANDOOR_MODEL=str(model_path), TANDOOR_VARIANT="debug"),
            check=True,
        )

        # Import into Tandoor strictly (ZERO gaps, no --accept-gaps!).
        imp = subprocess.run(
            [tandoor_bin, "import", "--model", str(model_path), "--variant", "debug"],
            cwd=root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        assert imp.returncode == 0, f"tandoor import failed:\nSTDOUT:\n{imp.stdout}\nSTDERR:\n{imp.stderr}"
        imported_app = (root / "app/tandoor.xdl").read_text(encoding="utf-8")
        assert "generateLocaleConfig true" in imported_app, imported_app
        assert "versionNames" in imported_app and "pseudoLocalesEnabled true" in imported_app, imported_app
        assert "abiFilters" in imported_app, imported_app
        assert "versionCodeOffsets" in imported_app and "versionCode 12340" in imported_app, imported_app
        assert "universalApk true" in imported_app and "arm64-v8a" in imported_app and "x86_64" in imported_app, imported_app

        # Build with Tandoor from the imported project and compare against Gradle's APKs.
        built = tandoor_run(tandoor_bin, root, "build", "--variant", "debug", "--once", "--locked")
        tandoor_dir = Path(built["apk"]).parent
        gradle_dir = root / "app/build/outputs/apk/debug"

        gradle_apks = sorted(p.name for p in gradle_dir.glob("*.apk"))
        tandoor_apks = sorted(p.name for p in tandoor_dir.glob("*.apk"))
        assert tandoor_apks == gradle_apks == [
            "app-arm64-v8a-debug.apk",
            "app-universal-debug.apk",
            "app-x86_64-debug.apk",
        ], (tandoor_apks, gradle_apks)

        for name in gradle_apks:
            g_apk, k_apk = gradle_dir / name, tandoor_dir / name
            expected = 12342 if "arm64" in name else 12344 if "x86" in name else 12340
            assert version_code(aapt2, g_apk) == version_code(aapt2, k_apk) == expected, name
            for apk in (g_apk, k_apk):
                version = "1.0" if "universal" in name else "1.0-" + name[4:-10]
                assert f"versionName='{version}'" in subprocess.check_output([aapt2, "dump", "badging", apk], text=True)
                assert {"en-rXA", "ar-rXB"} <= set(subprocess.check_output([aapt2, "dump", "configurations", apk], text=True).split())
            with ZipFile(g_apk) as gz, ZipFile(k_apk) as kz:
                g_libs = sorted(n for n in gz.namelist() if n.startswith("lib/"))
                k_libs = sorted(n for n in kz.namelist() if n.startswith("lib/"))
                if name == "app-universal-debug.apk":
                    assert g_libs == ["lib/arm64-v8a/libfoo.so", "lib/x86_64/libfoo.so"], g_libs
                assert k_libs == g_libs, (name, k_libs, g_libs)
                for lib in g_libs:
                    assert kz.read(lib) == gz.read(lib), (name, lib)
            for xml in ("res/xml/_generated_res_locale_config.xml", "res/xml-v35/_generated_res_locale_config.xml"):
                g_def, g_locs = parse_locale_xmltree(aapt2, g_apk, xml)
                k_def, k_locs = parse_locale_xmltree(aapt2, k_apk, xml)
                assert k_def == g_def, (name, xml, k_def, g_def)
                assert set(k_locs) == set(g_locs), (name, xml, k_locs, g_locs)

        # Change an ABI name without touching the universal output. The edited APKs match a clean build.
        before = {p.name: sha256(p) for p in tandoor_dir.glob("*.apk")}
        assert "1.0-arm64-v8a" in imported_app
        (root / "app/tandoor.xdl").write_text(imported_app.replace("1.0-arm64-v8a", "2.0-arm64"))
        tandoor_run(tandoor_bin, root, "build", "--variant", "debug", "--once", "--locked")
        after = {p.name: sha256(p) for p in tandoor_dir.glob("*.apk")}
        assert [n for n in after if before[n] != after[n]] == ["app-arm64-v8a-debug.apk"]
        clean = tandoor_run(tandoor_bin, root, "build", "--variant", "debug", "--once", "--locked", env={"TANDOOR_OUT": str(root / "clean")})
        assert after == {p.name: sha256(p) for p in Path(clean["apk"]).parent.glob("*.apk")}
        (root / "app/tandoor.xdl").write_text(imported_app)

        # Variant-dependent offsets and names cannot be represented by per-filter constants.
        w("app/build.gradle", app_gradle + """
androidComponents.onVariants(androidComponents.selector().all()) { v ->
    v.outputs.each { o ->
        if (!o.filters.empty) {
            if (v.name == "release") o.versionCode.set(12399)
            if (v.name == "release") o.versionName.set("custom")
        }
    }
}
""")
        bad_model = root / "bad-model.json"
        subprocess.run(
            [str(gradle_bin), "tandoorModel", "-q", "--no-daemon", "--no-configuration-cache", "-I", str(init_script)],
            cwd=root,
            env=dict(env, TANDOOR_MODEL=str(bad_model), TANDOOR_VARIANT="debug"),
            check=True,
        )
        refused = subprocess.run(
            [tandoor_bin, "import", "--model", str(bad_model), "--variant", "debug"],
            cwd=root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        combined = refused.stdout + "\n" + refused.stderr
        assert refused.returncode != 0, combined
        assert "variant-dependent per-ABI versionCode" in combined, combined
        assert "per-ABI versionName" in combined, combined

    print(f"Gradle {gradle_bin} parity + strict import checks passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle", type=Path, help="Optional path to gradle executable for AGP parity checks")
    args = parser.parse_args()
    tandoor_bin = find_tandoor()
    check_density(tandoor_bin)
    check_engine(tandoor_bin)
    gradle_bin = find_gradle(args.gradle)
    if gradle_bin:
        check_gradle_parity(tandoor_bin, gradle_bin)
    else:
        print("Skipping Gradle parity check (no gradle binary found)")
