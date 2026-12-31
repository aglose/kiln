"""Check SDK lint with two variants and ensure a fatal issue stops release packaging."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET

from lint_compare import fixture as feature_fixture


def run(*args, success=True, offline=True):
    flags = ["--offline"] if offline else []
    result = subprocess.run(["tandoor", *args, *flags, "--json", "--once"], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


with TemporaryDirectory() as directory:
    root = Path(directory) / "app & library"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".tandoor"))
    # The test adds dependencies offline. A locked build downloads artifacts
    # but doesn't populate the resolution metadata for both variants.
    subprocess.run(["tandoor", "lock", "--once"], cwd=root, check=True)
    app = root / "app"
    build = app / "tandoor.xdl"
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
        file = app / f"src/{source_set}/java/tandoor/example/{name}.java"
        file.parent.mkdir(parents=True)
        file.write_text(f"package tandoor.example; class {name} {{}}")
    # The first run may need the host's pinned AAPT2 even after locking.
    debug = run("lint", "--locked", offline=False)
    assert "MissingVersion" not in debug["reports"][0]["text"], debug
    descriptor = ET.parse(root / ".tandoor/debug/app/lint/project.xml")
    sources = descriptor.findall("module/src")
    assert {Path(s.get("file")).name for s in sources if s.get("test") == "true"} == {"Unit.java", "Device.java"}
    assert any(s.get("generated") == "true" and s.get("file").endswith("BuildConfig.java") for s in sources)
    assert any(s.get("file").endswith("MainActivity.kt") and s.get("test") is None for s in sources)
    assert "HardcodedText" not in debug["reports"][0]["text"], debug
    config = build.read_text()
    # The AGP baseline includes just one layout from the dependency. The
    # second, new diagnostic must stay visible in its own XML report.
    layouts = root / "greeting/src/main/res/layout"
    layouts.mkdir(parents=True, exist_ok=True)
    for name in ("existing", "added"):
        (layouts / f"{name}.xml").write_text(f"""<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="match_parent" android:layout_height="wrap_content" android:text="{name}" />
""")
    baseline = app / "dependencies.xml"
    baseline.write_text("""<issues format="6" client="gradle" dependencies="true">
  <issue id="HardcodedText" message="Hardcoded string &quot;existing&quot;, should use `@string` resource">
    <location file="src/main/res/layout/existing.xml" line="2"/>
  </issue>
</issues>""")
    original_baseline = baseline.read_bytes()
    build.write_text(config.replace("debug: {}", 'debug: { applicationIdSuffix ".debug" }')
                     .replace("xmlReport true", 'baseline "dependencies.xml", checkDependencies true, ignoreTestSources true, xmlReport true'))
    # As in AGP, the app's lint.xml makes the finding in the dependency fatal.
    ignored = run("lint", success=False)
    assert "MissingClass" not in ignored["reports"][0]["text"], ignored
    descriptor = ET.parse(root / ".tandoor/debug/app/lint/project.xml")
    assert not descriptor.findall("module/src[@test='true']")
    merged = root / ".tandoor/debug/app/AndroidManifest.xml"
    assert ET.parse(merged).getroot().get("package") == "tandoor.example.debug"
    view = descriptor.find("module/merged-manifest").get("file")
    assert ET.parse(view).getroot().get("package") == "tandoor.example"
    assert baseline.read_bytes() == original_baseline
    reports = {r["module"]: r for r in ignored["reports"]}
    assert set(reports) == {":app", ":greeting"}, reports
    assert reports[":app"]["ok"] and not reports[":greeting"]["ok"], reports
    library_xml = ET.parse(reports[":greeting"]["files"][0])
    findings = {(Path(i.find("location").get("file")).name, i.get("severity"))
                for i in library_xml.findall("issue[@id='HardcodedText']")}
    assert findings == {("added.xml", "Fatal")}, findings
    for name in ("existing", "added"):
        (layouts / f"{name}.xml").unlink()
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
    # A fresh check and one with a previous report must both stop packaging,
    # even when the minifier runs at the same time. Compare with standalone lint.
    expected = xml.read_bytes()
    xml.unlink()
    for flags in ([], ["--bundle"]):
        failure = run("build", "--variant", "release", *flags, success=False)
        assert "HardcodedText" in str(failure), failure
        assert xml.read_bytes() == expected
        for pattern in ("*.apk", "*.aab"):
            assert not list((root / ".tandoor/release/app").glob(pattern))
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
        (app / f"src/{source_set}/java/tandoor/example/{name}.java").write_text(
            f"package tandoor.example; class {name} {{ void inspect() {{ sample.Api.{kind}(); }} }}")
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
    main = ET.parse(root / ".tandoor/debug/app/lint/project.xml")
    assert not any(s.get("test") for s in main.findall("module/src"))
    for scope, name in [("test", "Unit"), ("androidTest", "Device")]:
        r = reports[f":app@{scope}"]
        assert not r["ok"], r
        issues = ET.parse(r["files"][0]).findall("issue[@id='CheckResult']")
        assert any(issue.find("location").get("file").endswith(f"/{name}.java") for issue in issues), r


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


# Mixed-module lint: compatible libraries share the app's combined report (preserving
# cross-module resource usage checks), while modules with separate baselines, stricter
# settings, or module-specific custom lint rules run in isolated reports so findings
# are neither dropped nor misattributed.
with TemporaryDirectory() as directory:
    root = Path(directory) / "mixed"
    write(root / "tandoor.xdl", """project {
  name "mixed-lint"
  defaultVariant "debug"
  tools { kotlin "2.3.0", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "tandoor.mixed.app"
  applicationId "tandoor.mixed.app"
  targetSdk 36
  versionCode 1
  versionName "1"
  lint { checkDependencies true, xmlReport true }
  dependencies { implementation [:projects.compat, :projects.baselined, :projects.strict, :projects.custom, :projects.rulemod] }
}
""")
    # :compat leaves xmlReport at default (false); it must still share :app's combined XML report.
    write(root / "compat/tandoor.xdl", """androidLibrary {
  namespace "tandoor.mixed.compat"
}
""")
    write(root / "baselined/tandoor.xdl", """androidLibrary {
  namespace "tandoor.mixed.baselined"
  lint { baseline "baseline.xml", xmlReport true }
}
""")
    write(root / "strict/tandoor.xdl", """androidLibrary {
  namespace "tandoor.mixed.strict"
  lint { warningsAsErrors true, xmlReport true }
}
""")
    write(root / "custom/tandoor.xdl", """androidLibrary {
  namespace "tandoor.mixed.custom"
  lint { disable ["UnusedResources"], xmlReport true }
}
""")
    write(root / "rules/tandoor.xdl", """jvmLibrary {}
""")
    write(root / "rules/src/main/resources/META-INF/services/com.android.tools.lint.client.api.IssueRegistry", "\n")
    write(root / "rulemod/tandoor.xdl", """androidLibrary {
  namespace "tandoor.mixed.rulemod"
  lint { checks [:projects.rules] }
}
""")
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    for mod in ("compat", "baselined", "strict", "custom", "rulemod"):
        write(root / f"{mod}/src/main/AndroidManifest.xml", "<manifest/>")
    write(root / "rulemod/src/main/res/layout/rulemod_title.xml", """<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="RuleMod" />
""")
    # :compat has a layout consumed ONLY by :app and an unused layout with HardcodedText.
    write(root / "compat/src/main/res/layout/consumed.xml", """<View xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="match_parent" android:layout_height="match_parent" />
""")
    write(root / "compat/src/main/res/layout/compat_title.xml", """<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="Compat" />
""")
    write(root / "app/src/main/java/tandoor/mixed/app/UseCompat.java", """package tandoor.mixed.app;
public class UseCompat { int layout() { return tandoor.mixed.compat.R.layout.consumed; } }
""")
    # :baselined baselines its own HardcodedText (same relative path as :strict and :custom),
    # while leaving a CheckResult unbaselined.
    write(root / "baselined/src/main/res/layout/title.xml", """<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="Baselined" />
""")
    write(root / "baselined/baseline.xml", """<issues format="6" by="lint 9.0">
  <issue id="HardcodedText" message="Hardcoded string &quot;Baselined&quot;, should use `@string` resource">
    <location file="src/main/res/layout/title.xml" line="2"/>
  </issue>
</issues>
""")
    write(root / "baselined/src/main/java/androidx/annotation/CheckResult.java",
          "package androidx.annotation; public @interface CheckResult {}")
    write(root / "baselined/src/main/java/tandoor/mixed/baselined/Api.java", """package tandoor.mixed.baselined;
public class Api {
    @androidx.annotation.CheckResult public static int compute() { return 1; }
    public static void ignored() { compute(); }
}
""")
    # :strict has warningsAsErrors true and a HardcodedText warning, so it alone must fail.
    write(root / "strict/src/main/res/layout/title.xml", """<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="Strict" />
""")
    # :custom disables UnusedResources and has a layout with HardcodedText.
    write(root / "custom/src/main/res/layout/title.xml", """<TextView xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="wrap_content" android:layout_height="wrap_content" android:text="Custom" />
""")
    # Lint never sees native code, so it must not build it. This NDK does not exist.
    native = root / "strict/tandoor.xdl"
    native.write_text(native.read_text().replace("androidLibrary {", """androidLibrary {
  nativeCode { cmake "src/main/cpp/CMakeLists.txt", ndk "0.0.0", abis ["arm64-v8a"] }"""))
    write(root / "strict/src/main/cpp/CMakeLists.txt", 'message(FATAL_ERROR "lint built native code")\n')
    # Leave a stale per-module report in :compat to verify combined mode cleans it up.
    stale = root / ".tandoor/debug/compat/lint/results.xml"
    write(stale, "<issues/>")

    mixed = run("lint", success=False, offline=False)
    reports = {r["module"]: r for r in mixed["reports"]}
    assert set(reports) == {":app", ":baselined", ":strict", ":custom", ":rulemod"}, reports
    assert not (root / ".tandoor/debug/strict/native").exists()

    # :app combined with :compat: passes, cleans stale :compat report, keeps consumed.xml clean,
    # and reports compat_title.xml HardcodedText + UnusedResources.
    assert reports[":app"]["ok"], reports[":app"]
    assert not stale.exists(), "stale isolated :compat report was not removed"
    app_model = ET.parse(root / ".tandoor/debug/app/lint/project.xml")
    assert {m.get("name") for m in app_model.findall("module")} == {":app", ":compat"}
    assert app_model.find("module[@name=':app']/dep[@module=':compat']") is not None
    app_issues = [(i.get("id"), Path(i.find("location").get("file")).name)
                  for i in ET.parse(reports[":app"]["files"][0]).findall("issue")]
    assert ("HardcodedText", "compat_title.xml") in app_issues, app_issues
    assert ("UnusedResources", "consumed.xml") not in app_issues, app_issues

    # :baselined ran separately: its baseline filtered its own HardcodedText,
    # kept its unbaselined CheckResult, and did NOT silence :compat or :strict.
    assert reports[":baselined"]["ok"], reports[":baselined"]
    base_issues = [i.get("id") for i in ET.parse(reports[":baselined"]["files"][0]).findall("issue")]
    assert "HardcodedText" not in base_issues, base_issues
    assert "CheckResult" in base_issues, base_issues

    # :strict ran separately with -Werror and failed on its own HardcodedText.
    assert not reports[":strict"]["ok"], reports[":strict"]
    strict_issues = [(i.get("id"), i.get("severity"))
                     for i in ET.parse(reports[":strict"]["files"][0]).findall("issue")]
    assert ("HardcodedText", "Error") in strict_issues, strict_issues

    # :custom ran separately with UnusedResources disabled; HardcodedText stays reported,
    # and UnusedResources is suppressed ONLY in :custom (still present for compat_title.xml in :app).
    assert reports[":custom"]["ok"], reports[":custom"]
    custom_issues = [i.get("id") for i in ET.parse(reports[":custom"]["files"][0]).findall("issue")]
    assert "UnusedResources" not in custom_issues, custom_issues
    assert "HardcodedText" in custom_issues, custom_issues
    assert ("UnusedResources", "compat_title.xml") in app_issues, app_issues

    # :rulemod ran separately so its lint-checks.jar does not leak into :app's combined descriptor.
    assert reports[":rulemod"]["ok"], reports[":rulemod"]
    rulemod_model = ET.parse(root / ".tandoor/debug/rulemod/lint/project.xml")
    assert any(c.get("file", "").endswith("rules/lint-checks.jar") for c in rulemod_model.findall("module/lint-checks"))
    assert not app_model.findall("module/lint-checks")
    rulemod_issues = [i.get("id") for i in ET.parse(reports[":rulemod"]["files"][0]).findall("issue")]
    assert "HardcodedText" in rulemod_issues, rulemod_issues
    # The app asks for XML. Even an isolated dependency with xmlReport off
    # contributes a report whose locations identify the owning module.
    locations = ET.parse(reports[":rulemod"]["files"][0]).findall("issue[@id='HardcodedText']/location")
    assert locations and all(Path(loc.get("file")).is_absolute() for loc in locations), locations

    # One process ran all five. Each must report what it reports in a process of its
    # own, which a quote in LINT_OPTS asks for: only the shell script can take that apart.
    def outputs(result):
        return [(r["module"], r["ok"], r["text"], [Path(f).read_bytes() for f in r["files"]]) for r in result["reports"]]

    def codes():
        return {f.parts[-3]: f.read_text() for f in root.glob(".tandoor/debug/*/lint/arguments.code")}

    def alone():
        for f in root.glob(".tandoor/debug/*/lint/arguments*"):
            f.unlink()
        os.environ["LINT_OPTS"] = "-Dtandoor.test='alone'"
        try:
            return run("lint", success=False)
        finally:
            del os.environ["LINT_OPTS"]

    together = outputs(mixed)
    assert codes() == {"app": "0", "baselined": "0", "strict": "1", "custom": "0", "rulemod": "0"}, codes()
    assert outputs(alone()) == together
    assert codes() == {}, codes()

    # A check that breaks down in the shared process has left findings out. Nobody
    # would notice, because :rulemod hides LintError. It must be looked at again.
    # The rule module carries it compiled, as it has no lint API to compile against.
    source = Path(directory) / "Rule.java"
    write(source, """package sample;
import com.android.tools.lint.client.api.IssueRegistry;
import com.android.tools.lint.detector.api.*;
import java.util.List;
public class Rule extends IssueRegistry {
    static final Issue ISSUE = Issue.create("ProbeLayout", "Probe", "Probe", Category.CORRECTNESS, 5, Severity.WARNING,
        new Implementation(Probe.class, Scope.RESOURCE_FILE_SCOPE));
    @Override public List<Issue> getIssues() { return List.of(ISSUE); }
    @Override public int getApi() { return ApiKt.CURRENT_API; }
    public static class Probe extends ResourceXmlDetector {
        @Override public void visitDocument(XmlContext context, org.w3c.dom.Document document) {
            if (Thread.currentThread().getName().startsWith("lint-")) throw new IllegalStateException("shared");
            context.report(ISSUE, document, context.getLocation(document), "Probe saw a layout");
        }
    }
}
""")
    tools = Path(os.environ["ANDROID_HOME"]) / "cmdline-tools" / os.environ.get("TANDOOR_CMDLINE_TOOLS", "latest")
    rules = root / "rules/src/main/resources"
    subprocess.run(["javac", "-nowarn", "-proc:none", "--release", "17", "-d", rules, "-cp", tools / "lib/lint-classpath.jar", source], check=True)
    write(rules / "META-INF/services/com.android.tools.lint.client.api.IssueRegistry", "sample.Rule\n")
    rulemod = root / "rulemod/tandoor.xdl"
    rulemod.write_text(rulemod.read_text().replace("checks [", 'disable ["LintError"], checks ['))
    # One at a time: whoever runs beside the failing check is looked at again, too.
    # Nothing from the first run may stand in for the others here.
    os.environ.update(TANDOOR_THREADS="1", TANDOOR_CACHE="off")
    broken = run("lint", success=False)
    assert "reports" in broken, broken
    del os.environ["TANDOOR_THREADS"], os.environ["TANDOOR_CACHE"]
    assert codes() == {"app": "0", "baselined": "0", "strict": "1", "custom": "0"}, codes()
    assert any("process of its own" in w for w in broken["warnings"]), broken["warnings"]
    probe, = [r for r in broken["reports"] if r["module"] == ":rulemod"]
    assert "Probe saw a layout" in probe["text"], probe
    assert outputs(alone()) == outputs(broken)

    # Warnings explain why the incompatible modules ran separately.
    warnings = "\n".join(mixed.get("warnings", []))
    for mod in (":baselined", ":strict", ":custom", ":rulemod"):
        assert mod in warnings, warnings


# Dynamic features belong to the app even with checkDependencies off. The
# feature still compiles against the base and its own unreported libraries.
with TemporaryDirectory() as directory:
    root = Path(directory).resolve()
    feature_fixture(root)
    app = root / "app/tandoor.xdl"
    app.write_text(app.read_text().replace("checkDependencies true, ", ""))
    report, = run("lint", offline=False)["reports"]
    assert report["module"] == ":app", report
    model = ET.parse(root / ".tandoor/debug/app/lint/project.xml")
    assert [m.get("name") for m in model.findall("module")] == [":app", ":maps"]
    assert model.find("module[@name=':app']/dep[@module=':maps']") is not None
    assert not model.findall("module[@name=':maps']/dep")

    def issues(report):
        return {(i.get("id"), Path(i.find("location").get("file")).name)
                for i in ET.parse(report["files"][0]).findall("issue")}

    before = issues(report)
    assert ("CheckResult", "MapView.java") in before, before
    assert ("UnusedResources", "maps_title.xml") in before, before
    assert ("UnusedResources", "map_frame.xml") not in before, before
    assert ("UnusedResources", "strings.xml") not in before, before

    # Removing the only use must restore the warning without a clean build.
    source = root / "maps/src/main/java/tandoor/parity/maps/MapView.java"
    source.write_text(source.read_text().replace("tandoor.parity.app.R.layout.map_frame", "0"))
    edited, = run("lint")["reports"]
    assert issues(edited) == before | {("UnusedResources", "map_frame.xml")}, edited

    # A feature with a different lint policy gets its own report, including
    # its genuinely unused layout. Its disabled checks must not affect the app.
    feature = root / "maps/tandoor.xdl"
    original = feature.read_text()
    feature.write_text(original.replace("dynamicFeature {", """dynamicFeature {
  lint { disable ["HardcodedText"], xmlReport true, warningsAsErrors true }"""))
    separate = run("lint", success=False)
    reports = {r["module"]: r for r in separate["reports"]}
    assert set(reports) == {":app", ":maps"}, reports
    assert reports[":app"]["ok"] and not reports[":maps"]["ok"], reports
    assert ("HardcodedText", "app_title.xml") in issues(reports[":app"]), reports
    feature_issues = issues(reports[":maps"])
    assert ("UnusedResources", "maps_title.xml") in feature_issues, feature_issues
    assert not ({"HardcodedText", "MissingVersion"} & {key for key, _ in feature_issues}), feature_issues
    assert any("UnusedResources" in w and ":maps" in w for w in separate["warnings"]), separate

    feature.write_text(original.replace("dynamicFeature {", "dynamicFeature {\n  lint { xmlReport true }"))
    write(root / "maps/lint.xml", '<lint><issue id="HardcodedText" severity="fatal"/></lint>')
    vital = run("lint", "--variant", "release", "--vital", success=False)
    reports = {r["module"]: r for r in vital["reports"]}
    assert reports[":app"]["ok"] and not reports[":maps"]["ok"], reports
    assert ("HardcodedText", "maps_title.xml") in issues(reports[":maps"]), reports


# The app may disable a check from a registry that a separate library does not
# load. As in AGP, the name is reported for the app and must not fail the library.
with TemporaryDirectory() as directory:
    root = Path(directory).resolve()
    write(root / "tandoor.xdl", """project {
  name "foreign-check"
  defaultVariant "debug"
  tools { kotlin "2.3.0", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "tandoor.foreign.app"
  applicationId "tandoor.foreign.app"
  targetSdk 36
  versionCode 1
  versionName "1"
  lint { checkDependencies true, xmlReport true, warningsAsErrors true, disable ["OnlyInTheApp"] }
  dependencies { implementation [:projects.library] }
}
""")
    write(root / "library/tandoor.xdl", 'androidLibrary {\n  namespace "tandoor.foreign.library"\n}\n')
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root / "library/src/main/AndroidManifest.xml", "<manifest/>")
    reports = {r["module"]: r for r in run("lint", success=False, offline=False)["reports"]}
    assert set(reports) == {":app", ":library"}, reports
    assert reports[":library"]["ok"], reports[":library"]
    assert "UnknownIssueId" in reports[":app"]["text"], reports[":app"]
