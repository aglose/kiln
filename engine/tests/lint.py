"""Check SDK lint with two variants and ensure a fatal issue stops release packaging."""
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET


def run(*args, success=True, offline=True):
    flags = ["--offline"] if offline else []
    result = subprocess.run(["kiln", *args, *flags, "--json", "--once"], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


with TemporaryDirectory() as directory:
    root = Path(directory) / "app & library"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".kiln"))
    # The test adds dependencies offline. A locked build downloads artifacts
    # but doesn't populate the resolution metadata for both variants.
    subprocess.run(["kiln", "lock", "--once"], cwd=root, check=True)
    app = root / "app"
    build = app / "kiln.xdl"
    build.write_text(build.read_text().replace("androidApplication {", """androidApplication {
  buildConfig [EXAMPLE: true]
  lint { checkReleaseBuilds true, xmlReport true, sarifReport true }"""))
    (app / "lint.xml").write_text('<lint><issue id="HardcodedText" severity="fatal"/></lint>')
    layout = app / "src/release/res/layout/title.xml"
    layout.parent.mkdir(parents=True)
    layout.write_text("""<TextView xmlns:android="http://schemas.android.com/apk/res/android"
        android:layout_width="wrap_content" android:layout_height="wrap_content"
        android:text="Only in release" />""")
    for source_set, name in [("test", "Unit"), ("androidTestDebug", "Device"), ("androidTestRelease", "Release")]:
        file = app / f"src/{source_set}/java/kiln/example/{name}.java"
        file.parent.mkdir(parents=True)
        file.write_text(f"package kiln.example; class {name} {{}}")
    # The first run may need the host's pinned AAPT2 even after locking.
    debug = run("lint", "--locked", offline=False)
    assert "MissingVersion" not in debug["reports"][0]["text"], debug
    descriptor = ET.parse(root / ".kiln/debug/app/lint/project.xml")
    sources = descriptor.findall("module/src")
    assert {Path(s.get("file")).name for s in sources if s.get("test") == "true"} == {"Unit.java", "Device.java"}
    assert any(s.get("generated") == "true" and s.get("file").endswith("BuildConfig.java") for s in sources)
    assert any(s.get("file").endswith("MainActivity.kt") and s.get("test") is None for s in sources)
    assert "HardcodedText" not in debug["reports"][0]["text"], debug
    config = build.read_text()
    build.write_text(config.replace('versionName "1.0"', ''))
    missing = run("lint")
    assert "MissingVersion" in missing["reports"][0]["text"], missing
    build.write_text(config)
    release = run("lint", "--variant", "release", "--vital", success=False)
    assert "reports" in release, release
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

    # Each test set sees its own compile path. Both JARs define the same class
    # but mark different methods, so merging the paths loses one diagnosis.
    annotation = Path(directory) / "CheckResult.java"
    annotation.write_text("package androidx.annotation; public @interface CheckResult {}")
    for kind, source_set, name in [("unit", "test", "Unit"), ("device", "androidTestDebug", "Device")]:
        api = Path(directory) / "Api.java"
        api.write_text(f"""package sample;
public class Api {{
    @androidx.annotation.CheckResult public static int {kind}() {{ return 1; }}
}}
""")
        classes = Path(directory) / kind
        subprocess.run(["javac", "-d", classes, annotation, api], check=True)
        subprocess.run(["jar", "cf", app / f"{kind}.jar", "-C", classes, "."], check=True)
        (app / f"src/{source_set}/java/kiln/example/{name}.java").write_text(
            f"package kiln.example; class {name} {{ void inspect() {{ sample.Api.{kind}(); }} }}")
    build.write_text(config.replace("androidApplication {", """androidApplication {
  testDependencies {
    unit { implementation [{ files ["unit.jar"] }] }
    device { implementation [{ files ["device.jar"] }] }
  }"""))
    (app / "lint.xml").write_text('<lint><issue id="CheckResult" severity="error"/></lint>')
    result = run("lint", success=False)
    assert "reports" in result, result
    reports = {r["module"]: r for r in result["reports"]}
    assert reports[":app"]["ok"], reports
    main = ET.parse(root / ".kiln/debug/app/lint/project.xml")
    assert not any(s.get("test") for s in main.findall("module/src"))
    for scope, name in [("test", "Unit"), ("androidTest", "Device")]:
        r = reports[f":app@{scope}"]
        assert not r["ok"], r
        issues = ET.parse(r["files"][0]).findall("issue[@id='CheckResult']")
        assert any(issue.find("location").get("file").endswith(f"/{name}.java") for issue in issues), r
