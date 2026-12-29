"""Import Paparazzi, AboutLibraries and an imperative asset generator from one Gradle build."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aboutlibraries import NAME, PLUGIN, android, import_errors
from aidl_apt import sha256, tandoor
from generated_assets import imperative
import paparazzi

INDEX = "\naboutLibraries { offlineMode = true }\n"
# A task other than the verified index still blocks the module.
EXTRA = """
tasks.register("extra") { doLast { } }
tasks.matching { it.name == "preparePaparazziDebugResources" }.configureEach { dependsOn "extra" }
"""

# What the other two importers supply must reach the rendered view.
READS = """\
package ex.ui;
import android.widget.TextView;
import app.cash.paparazzi.Paparazzi;
import org.junit.*;
public class CombinedTest {
    @Rule public Paparazzi paparazzi = new Paparazzi();
    @Test public void combined() throws Exception {
        var c = paparazzi.getContext();
        String index;
        try (var in = c.getResources().openRawResource(R.raw.aboutlibraries)) { index = new String(in.readAllBytes()); }
        String text = Text.asset(c, "one.json") + "|" + Text.asset(c, "two.json") + "|" + index.length() + "|" + index.hashCode();
        System.out.println("TEXT " + text);
        var view = new TextView(c);
        view.setText(text);
        paparazzi.snapshot(view, "combined");
    }
}
"""


def project(root, gradle):
    write = paparazzi.project(root)

    def edit(name, *changes):
        text = (root / name).read_text()
        for old, new in changes:
            assert old in text, (name, old)
            text = text.replace(old, new)
        return write(name, text)

    edit("settings.gradle", ("dependencyResolutionManagement", "pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }\ndependencyResolutionManagement"),
         ('":plain"', '":plain", ":gen", ":app"'))
    edit("build.gradle", ("mavenCentral() }\n", "mavenCentral(); gradlePluginPortal() }\n"),
         ("    dependencies {\n", f'    dependencies {{\n        classpath "{PLUGIN}:aboutlibraries-plugin:15.3.0"\n'))
    edit("gradle.properties", ("-Xmx1500m", "-Xmx1500m -XX:ActiveProcessorCount=2\norg.gradle.workers.max=2\norg.gradle.daemon.idletimeout=60000"))
    edit("ui/build.gradle", ('id "app.cash.paparazzi"', f'id "app.cash.paparazzi"; id "{PLUGIN}.android"'), ("dependencies {", INDEX + "dependencies {"))
    edit("theme/build.gradle", ('api project(":base")', 'api project(":base"); api project(":gen")'))
    # The app reaches the generator and both indexes first, through the library that renders.
    write("app/build.gradle", android("application", "app", "offlineMode = true", 'implementation project(":ui")', extra=(
        "android.defaultConfig { minSdk 28 }\n"
        "android.compileOptions { sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }\n")))
    for module in ("app", "gen"):
        write(f"{module}/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    # As in Element X, an Android library can contribute assets without an R class.
    write("gen/build.gradle", imperative("gen", "items") + "\nandroid.androidResources.enable = false\n")
    for name in ("one.json", "two.json"):
        write(f"inputs/{name}", name)
    write("gen/local.properties", f"items={root}/inputs/two.json,{root}/inputs/one.json\n")
    write("ui/src/test/java/ex/ui/CombinedTest.java", READS)
    write("gradlew", f'#!/bin/sh\nexec "{gradle}" "$@"\n').chmod(0o755)
    return write


def packed(apk):
    with ZipFile(apk) as archive:
        return {n: archive.read(n) for n in archive.namelist() if n.startswith("assets/") or n == NAME}


def check(root, gradle):
    write = project(root, gradle)
    font = root / "ui/src/main/res/font/plain.ttf"
    font.parent.mkdir(parents=True)
    font.write_bytes(paparazzi.layoutlib_font(root, gradle, write))
    build = root / "ui/build.gradle"
    original = build.read_text()
    subprocess.run([gradle, "-q", "--max-workers=2", ":ui:testDebugUnitTest", ":app:assembleDebug"], cwd=root, check=True, stdout=subprocess.DEVNULL)
    config = json.loads((root / "ui/build/intermediates/paparazzi/debug/resources.json").read_text())
    assert "org.example.gen" not in config["resourcePackageNames"]
    assert config["projectResourceDirs"][-1] == "build/generated/aboutLibraries/debug/res", config
    home = Path(os.environ.get("GRADLE_USER_HOME", Path.home() / ".gradle"))
    lines = paparazzi.said(paparazzi.printed(root / "ui/build/test-results/testDebugUnitTest"))[0]
    images = paparazzi.images(root / "ui/build/reports/paparazzi/debug")
    expected = packed(root / "app/build/outputs/apk/debug/app-debug.apk")
    assert {"assets/one.json", "assets/two.json", NAME} <= expected.keys() and len(images) == 2, (expected.keys(), images)
    index = (root / "ui/build/generated/aboutLibraries/debug" / NAME).read_bytes()
    aars = [paparazzi.tree_hashes(home / d) for d in config["aarExplodedDirs"]]

    report = tandoor(root, "import", "--variant", "debug")
    assert report["gaps"] == report["order"] == [], report
    model = {m["path"]: m for m in json.loads((root / ".tandoor/gradle.json").read_text())["modules"]}
    assert model[":ui"]["aboutLibraries"] and model[":ui"]["paparazzi"] and model[":gen"]["generatedAssets"][0]["fromProperty"] == "items"
    assert model[":gen"]["android"]["androidResources"] is False
    assert model[":ui"]["paparazzi"]["withoutSymbols"] == [":gen"]
    assert ":gen" in model[":ui"]["paparazzi"]["assets"] and ":gen" not in model[":ui"]["paparazzi"]["packages"]

    def run(out):
        env = {"TANDOOR_OUT": str(out)}
        options = ("--locked", "--offline", "--once")
        module, = tandoor(root, "test", ":ui", "--locked", "--once", env=env)["modules"]
        assert module["passed"] == 3, module
        apk = root / tandoor(root, "build", ":app", *options, env=env)["apk"]
        assert packed(apk) == expected, (packed(apk).keys(), expected.keys())
        at = out / "debug/ui@test"
        ours = json.loads((at / "paparazzi/resources.json").read_text())
        assert ours["resourcePackageNames"] == config["resourcePackageNames"], ours
        assert not (out / "debug/gen/R.jar").exists()
        assert (root / "ui" / ours["projectResourceDirs"][-1] / "raw/aboutlibraries.json").read_bytes() == index, ours
        store = Path(os.environ.get("TANDOOR_STORE", Path.home() / ".cache/tandoor"))
        assert [paparazzi.tree_hashes(store / d) for d in ours["aarExplodedDirs"]] == aars
        assert paparazzi.said(paparazzi.printed(at / "results"))[0] == lines
        assert paparazzi.images(at / "paparazzi/report") == images
        return sha256(apk)

    assert run(root / ".tandoor") == run(root / "clean")
    one = root / "inputs/one.json"

    def rendered(out, same):
        module, = tandoor(root, "test", ":ui", "--locked", "--offline", "--once", env={"TANDOOR_OUT": str(out)})["modules"]
        assert module["passed"] == 3 and module["same"] == same, module
        at = out / "debug/ui@test"
        return paparazzi.said(paparazzi.printed(at / "results"))[0], paparazzi.images(at / "paparazzi/report")

    # An edit of the generator's input must not leave the old picture.
    assert rendered(root / ".tandoor", True) == (lines, images)
    one.write_text("edited")
    edited = rendered(root / ".tandoor", False)
    assert any(line.startswith("TEXT edited|two.json|") for line in edited[0]) and edited[1] != images, edited
    assert edited == rendered(root / "clean-edit", False)
    one.write_text("one.json")
    assert rendered(root / ".tandoor", False) == (lines, images)
    print("One import of all three matches Gradle's tests, picture, index and assets, and a clean build")

    build.write_text(original + EXTRA)
    errors = "\n".join(import_errors(root, dict(os.environ), "--variant", "debug"))
    assert ":ui: testDebugUnitTest requires" in errors and "other actions, conditions or dependencies" in errors, errors
    assert "AboutLibraries" not in errors and "copyItems" not in errors, errors
    print("Another task before Paparazzi's is still refused")


if __name__ == "__main__":
    os.environ.setdefault("JAVA_TOOL_OPTIONS", "-XX:ActiveProcessorCount=2")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    with TemporaryDirectory() as directory:
        check(Path(directory).resolve(), parser.parse_args().gradle_home.resolve() / "bin/gradle")
