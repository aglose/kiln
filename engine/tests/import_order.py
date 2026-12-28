"""Check Android library, fixture, unit and device class paths against Gradle 9.9.4."""
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from aidl_apt import tandoor
from kapt import write
from splits_locale import find_gradle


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
        check(Path(folder), gradle)
