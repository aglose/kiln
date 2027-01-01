"""Check Compose stack trace mappings in R8 releases and bundles across app/library modules and Kotlin versions."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")


def build(root, *args):
    run = subprocess.run(["tandoor", "build", "--variant", "release", "--once", "--json", *args],
                         cwd=root, text=True, stdout=subprocess.PIPE)
    assert run.returncode == 0, run.stdout[:1000]
    return json.loads(run.stdout)


def check_mapping(mapping, expected_symbol):
    data = mapping.read_bytes()
    assert data.count(b"ComposeStackTrace -> $$compose:") == 1, data[-400:]
    compose_section = data.split(b"ComposeStackTrace -> $$compose:")[1]
    assert expected_symbol in compose_section, compose_section[:500]
    base = (mapping.parent / "mapping-base.txt").read_bytes()
    assert b"ComposeStackTrace -> $$compose:" not in base
    marker = b"# pg_map_hash: SHA-256 "
    original_header, original_tail = base.split(marker, 1)
    header, tail = data.split(marker, 1)
    expected, body = tail.split(b"\n", 1)
    assert header == original_header  # Includes pg_map_id.
    assert body.startswith(original_tail.split(b"\n", 1)[1])
    assert hashlib.sha256(body).hexdigest().encode() == expected
    return data


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def check_app_compose(kotlin="2.4.21", runtime="1.11.4"):
    with TemporaryDirectory() as directory:
        root = Path(directory)
        write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        write(root / "app/src/main/kotlin/Screen.kt", """package test.app
import androidx.compose.runtime.Composable

@Composable fun Screen() { Title() }
@Composable fun Title() { println("Tandoor") }
""")
        write(root / "tandoor.xdl", f"""project {{
  name "mapping"
  tools {{ kotlin "{kotlin}" }}
  defaults [Module {{ java 11 }}, Android {{ compileSdk 36, minSdk 28 }}]
}}
""")
        write(root / "app/tandoor.xdl", f"""androidApplication {{
  namespace "test.app"
  applicationId "test.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildTypes [release: {{ minify true, unsigned true, keepRules [:androidOptimize] }}]
  compose {{ addLibraries false }}
  dependencies {{ implementation ["androidx.compose.runtime:runtime:{runtime}"] }}
}}
""")
        mapping = root / ".tandoor/release/app/mapping.txt"
        build(root)
        first = check_mapping(mapping, b"test.app.ScreenKt.Screen(")
        flags = ["--offline", "--locked"]
        assert not build(root, *flags)["steps"]
        mapping.unlink()
        assert [s["step"] for s in build(root, *flags)["steps"]] == [":app compose mapping"]
        assert check_mapping(mapping, b"test.app.ScreenKt.Screen(") == first
        with ZipFile(build(root, *flags, "--bundle")["bundle"]) as archive:
            assert archive.read("BUNDLE-METADATA/com.android.tools.build.obfuscation/proguard.map") == first


def check_library_only_compose(kotlin, runtime):
    """App does NOT enable Compose; only a reachable library module does."""
    with TemporaryDirectory() as directory:
        root = Path(directory)
        write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        write(root / "ui/src/main/AndroidManifest.xml", "<manifest/>")
        write(root / "ui/src/main/kotlin/Screen.kt", """package test.ui
import androidx.compose.runtime.Composable

@Composable fun Screen() { Title() }
@Composable fun Title() { println("TandoorLib") }
fun uiTag(): String = "ui"
""")
        write(root / "app/src/main/kotlin/Entry.kt", """package test.app
class Entry {
    fun keep() = test.ui.uiTag()
}
""")
        write(root / "tandoor.xdl", f"""project {{
  name "mapping-lib"
  tools {{ kotlin "{kotlin}" }}
  defaults [Module {{ java 11 }}, Android {{ compileSdk 36, minSdk 28 }}]
}}
""")
        write(root / "ui/tandoor.xdl", f"""androidLibrary {{
  namespace "test.ui"
  compose {{ addLibraries false }}
  dependencies {{ implementation ["androidx.compose.runtime:runtime:{runtime}"] }}
}}
""")
        write(root / "app/tandoor.xdl", """androidApplication {
  namespace "test.app"
  applicationId "test.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildTypes [release: { minify true, unsigned true, keepRules [:androidOptimize] }]
  dependencies { implementation [:projects.ui] }
}
""")
        mapping = root / ".tandoor/release/app/mapping.txt"
        first_apk_result = build(root)
        first = check_mapping(mapping, b"test.ui.ScreenKt.Screen(")
        first_apk_bytes = Path(first_apk_result["apk"]).read_bytes()
        flags = ["--offline", "--locked"]
        assert not build(root, *flags)["steps"]
        mapping.unlink()
        assert [s["step"] for s in build(root, *flags)["steps"]] == [":app compose mapping"]
        assert check_mapping(mapping, b"test.ui.ScreenKt.Screen(") == first
        first_bundle_result = build(root, *flags, "--bundle")
        first_bundle_bytes = Path(first_bundle_result["bundle"]).read_bytes()
        with ZipFile(first_bundle_result["bundle"]) as archive:
            assert archive.read("BUNDLE-METADATA/com.android.tools.build.obfuscation/proguard.map") == first

        # Clean rebuild must match incremental mapping, APK, and bundle byte for byte.
        shutil.rmtree(root / ".tandoor")
        clean_apk_result = build(root, *flags)
        assert check_mapping(mapping, b"test.ui.ScreenKt.Screen(") == first
        assert Path(clean_apk_result["apk"]).read_bytes() == first_apk_bytes
        clean_bundle_result = build(root, *flags, "--bundle")
        assert Path(clean_bundle_result["bundle"]).read_bytes() == first_bundle_bytes

        # If a Kotlin compiler version/lock does not provide compose-group-mapping,
        # the build still succeeds and emits a clear diagnostic naming the artifact.
        lock_file = root / "tandoor.lock"
        lock_lines = lock_file.read_text().splitlines()
        pruned = []
        skip = False
        for line in lock_lines:
            if line == "[tool compose-mapping]":
                skip = True
                continue
            if skip and line.startswith("["):
                skip = False
            if not skip:
                pruned.append(line)
        lock_file.write_text("\n".join(pruned) + "\n")
        shutil.rmtree(root / ".tandoor")
        fallback = build(root, *flags)
        warnings = [w["message"] if isinstance(w, dict) else str(w) for w in fallback.get("warnings", [])]
        expected_artifact = f"org.jetbrains.kotlin:compose-group-mapping:{kotlin}"
        assert any(expected_artifact in w and f"Kotlin {kotlin}" in w for w in warnings), warnings
        assert b"ComposeStackTrace -> $$compose:" not in mapping.read_bytes()
        assert not (mapping.parent / "mapping-base.txt").exists()


check_app_compose("2.4.21", "1.11.4")
check_library_only_compose("2.4.21", "1.11.4")
check_library_only_compose("2.3.0", "1.10.0")
