"""Check SDK lint with two variants and ensure a fatal issue stops release packaging."""
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET


def run(*args, success=True):
    result = subprocess.run(["kiln", *args, "--offline", "--json", "--once"], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


with TemporaryDirectory() as directory:
    root = Path(directory) / "app & library"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".kiln"))
    app = root / "app"
    build = app / "kiln.xdl"
    build.write_text(build.read_text().replace("androidApplication {", """androidApplication {
  lint { checkReleaseBuilds true, xmlReport true, sarifReport true }"""))
    (app / "lint.xml").write_text('<lint><issue id="HardcodedText" severity="fatal"/></lint>')
    layout = app / "src/release/res/layout/title.xml"
    layout.parent.mkdir(parents=True)
    layout.write_text("""<TextView xmlns:android="http://schemas.android.com/apk/res/android"
        android:layout_width="wrap_content" android:layout_height="wrap_content"
        android:text="Only in release" />""")
    debug = run("lint")
    assert "HardcodedText" not in debug["reports"][0]["text"], debug
    release = run("lint", "--variant", "release", "--vital", success=False)
    report = release["reports"][0]
    xml, sarif = map(Path, report["files"])
    assert any(i.get("id") == "HardcodedText" for i in ET.parse(xml).findall("issue")), report
    assert json.loads(sarif.read_text())["runs"], report
    assert "HardcodedText" in str(run("build", "--variant", "release", success=False))
    assert not list((root / ".kiln/release/app").glob("*.apk"))
    build.write_text(build.read_text().replace("xmlReport true", 'disable ["HardcodedText"], xmlReport true'))
    run("lint", "--variant", "release", "--vital")
    build.write_text(build.read_text().replace("xmlReport true", 'baseline "missing.xml", xmlReport true'))
    assert "missing.xml" in str(run("lint", success=False))
    assert not (app / "missing.xml").exists()
