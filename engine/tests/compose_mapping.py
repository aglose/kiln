"""Check Compose stack trace mappings in an R8 release and its app bundle."""
import hashlib
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile


def build(*args):
    run = subprocess.run(["kiln", "build", "--variant", "release", "--once", "--json", *args],
                         cwd=root, text=True, stdout=subprocess.PIPE)
    assert run.returncode == 0, run.stdout[:1000]
    return json.loads(run.stdout)


def check():
    data = mapping.read_bytes()
    assert data.count(b"ComposeStackTrace -> $$compose:") == 1
    assert b"test.app.ScreenKt.Screen(" in data.split(b"ComposeStackTrace -> $$compose:")[1]
    assert b"ComposeStackTrace -> $$compose:" not in (mapping.parent / "mapping-base.txt").read_bytes()
    headers = data.split(b"# pg_map_hash: SHA-256 ", 1)
    expected, body = headers[1].split(b"\n", 1)
    assert hashlib.sha256(body).hexdigest().encode() == expected
    return data


with TemporaryDirectory() as directory:
    root = Path(directory)
    source = root / "app/src/main"
    (source / "kotlin").mkdir(parents=True)
    (source / "AndroidManifest.xml").write_text("<manifest><application/></manifest>")
    (source / "kotlin/Screen.kt").write_text("""package test.app
import androidx.compose.runtime.Composable

@Composable fun Screen() { Title() }
@Composable fun Title() { println("Kiln") }
""")
    (root / "kiln.xdl").write_text("""project {
  name "mapping"
  tools { kotlin "2.4.21" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 28 }]
}
""")
    (root / "app/kiln.xdl").write_text("""androidApplication {
  namespace "test.app"
  applicationId "test.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildTypes [release: { minify true, unsigned true, keepRules [:androidOptimize] }]
  compose { addLibraries false }
  dependencies { implementation ["androidx.compose.runtime:runtime:1.11.4"] }
}
""")
    mapping = root / ".kiln/release/app/mapping.txt"
    build()
    first = check()
    flags = ["--offline", "--locked"]
    assert not build(*flags)["steps"]
    mapping.unlink()
    assert [s["step"] for s in build(*flags)["steps"]] == [":app compose mapping"]
    assert check() == first
    with ZipFile(build(*flags, "--bundle")["bundle"]) as archive:
        assert archive.read("BUNDLE-METADATA/com.android.tools.build.obfuscation/proguard.map") == first
