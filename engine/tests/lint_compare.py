"""Compare Gradle lintDebug with Kiln SDK lint on the same app and library."""
import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def fixture(root):
    write(root / "settings.gradle", """\
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "comparison"
include ":app", ":shared"
""")
    write(root / "build.gradle", """\
buildscript {
    repositories { google(); mavenCentral() }
    dependencies { classpath "com.android.tools.build:gradle:9.3.2" }
}
""")
    write(root / "kiln.xdl", """\
project {
  name "comparison"
  defaultVariant "debug"
  tools { kotlin "2.3.0", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    write(root / "app/build.gradle", """\
plugins { id "com.android.application" }
android {
    namespace "kiln.parity.app"
    compileSdk 36
    defaultConfig {
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1"
    }
    lint {
        checkDependencies = true
        xmlReport = true
        htmlReport = false
    }
}
dependencies { implementation project(":shared") }
""")
    write(root / "app/kiln.xdl", """\
androidApplication {
  namespace "kiln.parity.app"
  applicationId "kiln.parity.app"
  targetSdk 36
  versionCode 1
  versionName "1"
  lint { checkDependencies true, xmlReport true }
  dependencies { implementation [:projects.shared] }
}
""")
    write(root / "shared/build.gradle", """\
plugins { id "com.android.library" }
android {
    namespace "kiln.parity.shared"
    compileSdk 36
    defaultConfig { minSdk 24 }
}
""")
    write(root / "shared/kiln.xdl", """\
androidLibrary {
  namespace "kiln.parity.shared"
  lint { xmlReport true }
}
""")
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root / "shared/src/main/AndroidManifest.xml", "<manifest/>")
    for module in ("app", "shared"):
        write(root / f"{module}/src/main/res/layout/{module}_title.xml", """\
<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="wrap_content"
    android:layout_height="wrap_content"
    android:text="Title" />
""")
    # The only reference to this library layout is in the consuming app.
    write(root / "shared/src/main/res/layout/consumed.xml", """\
<View xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="match_parent"
    android:layout_height="match_parent" />
""")
    # Define the annotation locally so no app dependencies are needed. Both
    # the library and its consumer ignore the annotated method's result.
    write(root / "shared/src/main/java/androidx/annotation/CheckResult.java", """\
package androidx.annotation;
public @interface CheckResult {}
""")
    write(root / "shared/src/main/java/kiln/parity/shared/Api.java", """\
package kiln.parity.shared;
public class Api {
    @androidx.annotation.CheckResult public static int answer() { return 42; }
    public static void inspect() { answer(); }
}
""")
    write(root / "app/src/main/java/kiln/parity/app/Caller.java", """\
package kiln.parity.app;
public class Caller {
    void inspect() { kiln.parity.shared.Api.answer(); }
    int layout() { return kiln.parity.shared.R.layout.consumed; }
}
""")


def findings(root, module, report, *, gradle=False):
    """Normalize absolute or module-relative paths before matching findings."""
    result = Counter()
    for issue in ET.parse(report).findall("issue"):
        location = issue.find("location")
        if location is None:
            raise AssertionError(f"{report}: unlocated lint finding {issue.attrib}")
        source = (root / module / location.attrib["file"]).resolve().relative_to(root)
        line = location.get("line", "?")
        key = f"{source}:{line} {issue.attrib['severity']} [{issue.attrib['id']}]"
        if gradle and source.name == "build.gradle":
            # These checks can vary as newer SDKs and dependencies are published.
            print(f"Gradle build script: {key} {issue.get('message')}")
        else:
            result[key] += 1
    return result


def compare(gradle, kiln):
    # Independent controls catch a skipped module or a detector disabled in both tools.
    required = Counter([
        "app/src/main/java/kiln/parity/app/Caller.java:3 Warning [CheckResult]",
        "shared/src/main/java/kiln/parity/shared/Api.java:4 Warning [CheckResult]",
        "app/src/main/res/layout/app_title.xml:4 Warning [HardcodedText]",
        "shared/src/main/res/layout/shared_title.xml:4 Warning [HardcodedText]",
        "app/src/main/res/layout/app_title.xml:1 Warning [UnusedResources]",
        "shared/src/main/res/layout/shared_title.xml:1 Warning [UnusedResources]",
    ])
    for finding in sorted((gradle & kiln).elements()):
        print(f"Both: {finding}")
    differences = [f"Used resource marked unused: {key}" for key in gradle | kiln
                   if "res/layout/consumed.xml:" in key and "[UnusedResources]" in key]
    for category, delta in [("Missing Gradle control", required - gradle),
                            ("Only Gradle", gradle - kiln), ("Only Kiln", kiln - gradle)]:
        differences.extend(f"{category}: {item}" for item in sorted(delta.elements()))
    if differences:
        raise AssertionError("\n".join(differences))


def check(gradle, offline):
    flags = ["--offline"] if offline else []
    with TemporaryDirectory() as folder:
        root = Path(folder).resolve()
        fixture(root)
        subprocess.run([gradle, ":app:lintDebug", "--no-daemon", "--max-workers=1",
                        "-Dorg.gradle.jvmargs=-Xmx768m -XX:ActiveProcessorCount=2", *flags],
                       cwd=root, check=True, timeout=420)
        reference = findings(root, "app", root / "app/build/reports/lint-results-debug.xml", gradle=True)
        process = subprocess.run(["kiln", "lint", "--once", "--json", *flags], cwd=root,
                                 stdout=subprocess.PIPE, text=True, timeout=300)
        if process.returncode:
            raise AssertionError(f"Kiln lint failed ({process.returncode}): {process.stdout}")
        data = json.loads(process.stdout)
        if not data["ok"] or [r["module"] for r in data["reports"]] != [":app"]:
            raise AssertionError(f"Expected one combined app report: {data}")
        model = ET.parse(root / ".kiln/debug/app/lint/project.xml")
        if model.find("module[@name=':app']/dep[@module=':shared']") is None:
            raise AssertionError("SDK lint model lost :app's dependency on :shared")
        [xml] = data["reports"][0]["files"]
        compare(reference, findings(root, "app", Path(xml)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    check(args.gradle_home.resolve() / "bin/gradle", args.offline)
