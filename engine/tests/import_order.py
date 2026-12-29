"""Check JVM and Android class paths against Gradle 9.9.4."""
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aidl_apt import tandoor
from kapt import write
from splits_locale import find_gradle


def check_jvm(root, gradle):
    write(root, "settings.gradle", '''rootProject.name = "order"
include ":lib"
dependencyResolutionManagement { repositories { maven { url = uri("repo") } } }
''')
    for name, packaging in [("before", "jar"), ("middle", "multi-release-jar"), ("after", "jar")]:
        pom = write(root, f"repo/example/{name}/1/{name}-1.pom", f"""<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>example</groupId><artifactId>{name}</artifactId><version>1</version>
  <packaging>{packaging}</packaging>
</project>""")
        with ZipFile(pom.with_suffix(".jar"), "w") as jar:
            jar.writestr("name", name)
    write(root, "lib/src/test/java/Example.java", "class Example {}")
    write(root, "lib/build.gradle", '''plugins { id "java-library" }
dependencies {
    testImplementation "example:before:1"
    testImplementation "example:middle:1"
    testImplementation "example:after:1"
}
afterEvaluate {
    file("runtime.txt").text = configurations.testRuntimeClasspath.files*.path.join("\\n")
}
''')
    model = root / "model.json"
    script = Path(__file__).resolve().parents[1] / "import/model.init.gradle"
    subprocess.run([gradle, "tandoorModel", "-q", "--offline", "--no-configuration-cache",
                    "--max-workers=2", "-I", script], cwd=root, check=True, timeout=180,
                   env=dict(os.environ, TANDOOR_MODEL=str(model)))
    lib = next(m for m in json.loads(model.read_text())["modules"] if m["path"] == ":lib")
    runtime = lib["testRuntime"]
    expected = (root / "lib/runtime.txt").read_text().splitlines()
    assert [Path(f).name for f in expected] == ["before-1.jar", "middle-1.jar", "after-1.jar"]
    assert {e.get("rank") for e in runtime} == {0, 1, 2}, runtime
    assert [f for e in sorted(runtime, key=lambda e: e["rank"]) for f in e["files"]] == expected


def check(root, gradle):
    write(root, "settings.gradle", '''dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "order"
include ":app", ":lib", ":shared", ":other"
''')
    write(root, "build.gradle", '''buildscript {
    repositories { google(); mavenCentral() }
    dependencies { classpath "com.android.tools.build:gradle:9.3.2" }
}
''')
    # All libraries have a common API dependency after a module-specific one.
    # Hoisting the common suffix into defaults changes the order of consumers too.
    for module, first in [("lib", "commons-io:commons-io:2.16.1"),
                          ("shared", "org.hamcrest:hamcrest-core:1.3"),
                          ("other", "org.apache.commons:commons-lang3:3.14.0"),
                          ("app", None)]:
        app = module == "app"
        plugin = "application" if app else "library"
        settings = "defaultConfig { applicationId 'order.app'; targetSdk 36; versionCode 1; versionName '1' }" if app else ""
        if module == "lib":
            settings = "testFixtures { enable = true }"
        deps = (f'api "{first}"\n    api "com.google.code.gson:gson:2.11.0"' if first else
                'implementation project(":lib")\n    implementation project(":other")')
        if module in ("lib", "app"):
            deps += '''
    implementation project(":shared")
    testImplementation "junit:junit:4.13.2"
    androidTestImplementation "junit:junit:4.13.2"
    androidTestRuntimeOnly "org.hamcrest:hamcrest-library:1.3"'''
            for scope in ("test", "androidTest"):
                write(root, f"{module}/src/{scope}/java/Example.java", "class Example {}")
        if module == "lib":
            deps += '\n    testFixturesImplementation "com.google.code.findbugs:jsr305:3.0.2"'
            write(root, "lib/src/testFixtures/java/Fixture.java", "class Fixture {}")
        write(root, f"{module}/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        write(root, f"{module}/build.gradle", f'''plugins {{ id "com.android.{plugin}" }}
android {{
    namespace "order.{module}"
    compileSdk 36
    defaultConfig {{ minSdk 24 }}
    compileOptions {{ sourceCompatibility JavaVersion.VERSION_17; targetCompatibility JavaVersion.VERSION_17 }}
    {settings}
}}
dependencies {{
    {deps}
}}
''')
    env = {"PATH": str(gradle.parent) + os.pathsep + os.environ["PATH"]}
    for args in [("import",), ("check", "--gradle", "--offline"), ("check", "--model", ".tandoor/gradle.json")]:
        report = tandoor(root, *args, "--once", env=env)
        assert report["gaps"] == report["order"] == [], report
    lock = (root / "tandoor.lock").read_text()
    for target in [":lib", ":lib@test", ":lib@testFixtures", ":lib@androidTest", ":app@test", ":app@androidTest"]:
        assert f"[compile {target} debug]" in lock, target
    print("Verified library, fixture, unit and device class path order")


if __name__ == "__main__":
    gradle = find_gradle(None)
    if gradle is None:
        raise SystemExit("Install Gradle 9.9.4 or put it on PATH")
    with TemporaryDirectory() as folder:
        check_jvm(Path(folder), gradle)
    with TemporaryDirectory() as folder:
        check(Path(folder), gradle)
