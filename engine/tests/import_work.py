"""Check the real Gradle model without running the app's task graph."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from zipfile import ZipFile

from model_rate_limit import rate_limited


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def run_model(command, root, env):
    """Only the first online classpath resolution can retry a Central throttle."""
    if "--offline" in command:
        subprocess.run(command, cwd=root, check=True, timeout=360, env=env)
        return
    model = Path(env["TANDOOR_MODEL"])
    if model != root / "model.json" or os.path.lexists(model):
        raise ValueError("Expected a fresh Gradle model destination")
    deadline = time.monotonic() + 360
    for delay in (60, 120, None):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise subprocess.TimeoutExpired(command, 360)
        try:
            result = subprocess.run(command, cwd=root, check=False, timeout=remaining,
                                    env=env, stderr=subprocess.PIPE)
        except subprocess.TimeoutExpired as error:
            sys.stderr.write((error.stderr or b"").decode("utf-8", "replace"))
            raise
        diagnostic = result.stderr.decode("utf-8", "replace")
        sys.stderr.write(diagnostic)
        if (result.returncode == 1 and delay is not None and rate_limited(diagnostic)
                and time.monotonic() + delay < deadline):
            model.unlink(missing_ok=True)
            print(f"Maven Central throttled Gradle classpath resolution. Retrying in {delay}s.", file=sys.stderr)
            time.sleep(delay)
            continue
        result.check_returncode()
        if model.is_symlink() or not model.is_file() or model.stat().st_nlink != 1:
            raise ValueError("Missing or redirected Gradle model")
        return


def check(gradle, offline):
    script = Path(__file__).resolve().parents[1] / "import/model.init.gradle"
    with TemporaryDirectory() as folder:
        root = Path(folder)
        model = root / "model.json"
        write(root / "settings.gradle", """\
dependencyResolutionManagement { repositories {
    ivy {
        name = "localNightlies"
        url = uri("releases")
        patternLayout { artifact("[module]/v[revision]/[artifact]-[revision](-[classifier])(.[ext])") }
        metadataSources { gradleMetadata() }
        content { includeGroup("fixture") }
    }
    ivy {
        name = "groupedNightlies"
        url = uri("releases")
        patternLayout {
            m2compatible = true
            artifact("[organisation]/[module]/[revision]/[artifact]-[revision](-[classifier]).[ext]")
        }
        metadataSources { gradleMetadata() }
        content { includeGroup("fixture.group") }
    }
    ivy {
        name = "dottedNightlies"
        url = uri("releases")
        patternLayout { artifact("[organization]/[module]/[revision]/[artifact]-[revision](-[classifier])(.[ext])") }
        metadataSources { gradleMetadata() }
        content { includeGroup("fixture.dotted") }
    }
    maven {
        url = uri("filtered")
        content {
            includeGroupAndSubgroups("example.public")
            excludeGroupAndSubgroups("example.public.internal")
        }
    }
    google()
    // Google's mirror first: Maven Central can throttle a shared runner for minutes.
    maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2/") }
    mavenCentral()
} }
rootProject.name = "wiring"
include ":app", ":tools", ":shared", ":strings"
""")
        write(root / "build.gradle", """\
buildscript {
    repositories { google(); maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2/") }; mavenCentral() }
    dependencies { classpath "com.android.tools.build:gradle:9.3.2" }
}
""")
        write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        for group, directory in [("fixture", "sdk/v1"), ("fixture.group", "fixture/group/sdk/1"),
                                 ("fixture.dotted", "fixture.dotted/sdk/1")]:
            release = root / "releases" / directory
            write(release / "sdk-1.module", json.dumps({
                "formatVersion": "1.1", "component": {"group": group, "module": "sdk", "version": "1"},
                "variants": [{"name": "runtime", "attributes": {"org.gradle.usage": "java-runtime"},
                              "files": [{"name": "sdk-1.jar", "url": "sdk-1.jar"}]}],
            }))
            with ZipFile(release / "sdk-1.jar", "w") as jar:
                jar.writestr("example.txt", group)
        # A project-local compiler plugin masquerading as a routine support JAR.
        # The model must expose the actual file without loading its provider.
        plugin = root / "app/annotations-13.0.jar"
        with ZipFile(plugin, "w") as jar:
            jar.writestr("META-INF/services/org.jetbrains.kotlin.compiler.plugin.CompilerPluginRegistrar",
                         "example.HiddenRegistrar\n")
        helper = root / "app/fixtures/local helper.apk"
        write(helper, "Model only. Do not install.")
        write(root / "app/build.gradle", """\
import com.android.build.api.instrumentation.*
import org.objectweb.asm.ClassVisitor
plugins { id "com.android.application" }
abstract class HiddenVisitor implements AsmClassVisitorFactory<InstrumentationParameters.None> {
    boolean isInstrumentable(ClassData data) { throw new GradleException("visitor executed during import") }
    ClassVisitor createClassVisitor(ClassContext context, ClassVisitor next) {
        throw new GradleException("visitor executed during import")
    }
}
androidComponents.beforeVariants(androidComponents.selector().withBuildType("disabled")) { it.enable = false }
android {
    signingConfigs.debug {
        storeFile file("signature/project.jks")
        keyAlias "androiddebugkey"
        keyPassword "android"
        storePassword project.hasProperty("differentRelease") ? "private-password-fixture" : "android"
    }
    buildTypes { disabled { initWith debug } }
    buildFeatures { buildConfig = true }
    splits {
        abi {
            enable true
            reset()
            include "x86_64", "arm64-v8a"
            universalApk true
        }
    }
    namespace "org.example.app"
    compileSdk 36
    defaultConfig {
        applicationId "org.example.app"
        minSdk 24
        targetSdk 36
        versionCode 1
        versionName "1"
    }
}
androidComponents.onVariants(androidComponents.selector().all()) { variant ->
    if (project.hasProperty("differentRelease") && variant.name == "debug") {
        variant.instrumentation.transformClassesWith(HiddenVisitor, InstrumentationScope.PROJECT) {}
    }
    variant.outputs.each { output ->
        def different = project.hasProperty("differentRelease") && variant.name == "release"
        output.versionCode.set(output.filters.isEmpty() ? (different ? 39 : 37) : 42)
    }
}
dependencies {
    runtimeOnly "fixture:sdk:1"
    runtimeOnly "fixture.group:sdk:1"
    runtimeOnly "fixture.dotted:sdk:1"
    implementation project(":shared")
    androidTestUtil files("fixtures/local helper.apk")
}
evaluationDependsOn(":tools")
def stagedWork = project(":tools").tasks.named("prepare").get()
tasks.configureEach { task ->
    if (task.name == "compileDebugKotlin") task.pluginClasspath.from(files("annotations-13.0.jar"))
    if (task.name == "preDebugBuild") {
        task.dependsOn stagedWork
        task.finalizedBy ":tools:finish"
    }
    if (task.name == "preReleaseBuild") task.dependsOn ":tools:releaseOnly"
}
""")
        write(root / "shared/build.gradle", 'plugins { id "java-library" }\n')
        write(root / "strings/src/main/AndroidManifest.xml", "<manifest/>")
        write(root / "strings/build.gradle.kts", """\
plugins { id("com.android.library") }
tasks.matching { it.name == "compileReleaseKotlin" }.configureEach {
    doFirst("private-release-action") { error("wrong variant") }
}
if (project.hasProperty("differentRelease")) {
    tasks.matching { it.name == "preDebugBuild" }.configureEach { dependsOn("kotlinDslAccessorsReport") }
    tasks.configureEach {
        when (name) {
            "compileDebugKotlin" -> {
                doFirst("private-first-action") { error("compiler action ran") }
                onlyIf("private-condition") { error("predicate ran") }
            }
            "compileDebugJavaWithJavac" -> actions.clear()
            "mergeDebugResources" -> {
                onlyIf { error("resource predicate ran") }
                doLast { error("resource action ran") }
            }
            "preDebugBuild" -> doLast("private-last-action") { error("extra action ran") }
        }
    }
}
android {
    namespace = "org.example.strings"
    compileSdk = 36
    buildFeatures { resValues = true }
    defaultConfig {
        val base = "org.example"
        val external = providers.environmentVariable("FIXTURE_VALUE").get()
        manifestPlaceholders["publicRoute"] = "$base.debug"
        manifestPlaceholders["privateRoute"] = "$external.debug"
        resValue("string", "label", "$base preview")
    }
}
""")
        write(root / "tools/build.gradle", """\
def guard = { throw new GradleException("tandoorModel executed custom work") }
tasks.register("prepare") { dependsOn "stage" }
tasks.register("stage") { dependsOn "rewrite" }
tasks.register("rewrite") { doLast guard }
tasks.register("finish") { finalizedBy "checkClasses" }
tasks.register("checkClasses") { doLast guard }
tasks.register("releaseOnly") { doLast guard }
tasks.register("unrelated") { doLast guard }
""")
        command = [str(gradle), "tandoorModel", "-q", "--no-configuration-cache",
                   "--parallel", "--max-workers=2", "-I", str(script)]
        if offline:
            command.append("--offline")
        env = dict(os.environ, TANDOOR_MODEL=str(model), FIXTURE_VALUE="private-fixture-value")
        run_model(command, root, dict(env, TANDOOR_VARIANT="debug"))
        data = json.loads(model.read_text(encoding="utf-8"))
        modules = {mod["path"]: mod for mod in data["modules"]}
        app = modules[":app"]
        assert {r["moduleDirectory"]: r["only"] for r in data["repositories"] if "moduleDirectory" in r} == {
            "[module]/v[revision]": ["fixture:sdk:1"],
            "[organisationPath]/[module]/[revision]": ["fixture.group:sdk:1"],
            "[organisation]/[module]/[revision]": ["fixture.dotted:sdk:1"],
        }
        assert not data["unverifiedIvy"]
        filtered, = [r for r in data["repositories"] if r["url"].rstrip("/").endswith("/filtered")]
        assert filtered["only"] == ["example.public", "example.public.*"]
        assert filtered["except"] == ["example.public.internal", "example.public.internal.*"]
        assert not data["unverifiedFilters"]
        assert app["android"]["standardDebugCredentials"] is True
        assert app["effective"]["signing"]["file"] == str((root / "app/signature/project.jks").resolve())
        assert app["effective"]["splits"] == ["abi"]
        assert app["effective"]["versionCode"] == app["android"]["versionCode"] == 37
        assert app["android"]["declaredVersionCode"] == 1
        assert app["android"]["splits"]["abi"]["versionCodeOffsets"] == {"arm64-v8a": 5, "x86_64": 5}, app["effective"]
        assert "abiSplitUnsupported" not in app["effective"]
        strings = modules[":strings"]
        report_plugin = "org.gradle.kotlin.dsl.provider.plugins.KotlinScriptBasePlugin_Decorated"
        assert strings["inactiveTools"][report_plugin]
        assert not strings["extraWork"], strings["extraWork"]
        assert strings["android"]["placeholders"]["publicRoute"]["value"] == '"org.example.debug"'
        assert strings["effective"]["placeholderValues"]["privateRoute"]["value"] is None
        assert strings["effective"]["resourceValues"]["string/label"]["value"] == '"org.example preview"'
        assert env["FIXTURE_VALUE"] not in model.read_text()
        helpers = modules[":app"]["declared"]["androidTestUtil"]
        assert [h.get("files") for h in helpers] == [[str(helper.resolve())]], helpers
        jars = modules[":app"]["tasks"]["kotlin"]["pluginJars"]
        assert plugin.resolve() in [Path(jar).resolve() for jar in jars], jars
        work = modules[":app"]["extraWork"]
        assert not any(s.startswith(("added actions on :app:", "missing compiler action", "custom execution condition",
                                     "bytecode instrumentation")) for s in work), work
        assert "task :tools:rewrite wired to :tools:stage" in work, work
        assert "task :tools:checkClasses wired to :tools:finish" in work, work
        assert not any("releaseOnly" in s or "unrelated" in s for s in work), work
        assert not any(":shared:" in s for s in work), work
        assert not modules[":shared"]["extraWork"], modules[":shared"]["extraWork"]
        # A variant-specific override cannot become the app-wide version.
        subprocess.run([*command, "-PdifferentRelease"], cwd=root, check=True, timeout=360,
                       env=dict(env, TANDOOR_VARIANT="debug"))
        mixed = json.loads(model.read_text(encoding="utf-8"))
        strings = next(mod for mod in mixed["modules"] if mod["path"] == ":strings")
        assert report_plugin in strings["plugins"] and report_plugin not in strings.get("inactiveTools", {})
        assert any("task :strings:kotlinDslAccessorsReport wired to :strings:preDebugBuild" in s
                   for s in strings["extraWork"]), strings["extraWork"]
        assert {
            "added actions on :strings:compileDebugKotlin",
            "custom execution condition on :strings:compileDebugKotlin",
            "missing compiler action on :strings:compileDebugJavaWithJavac",
            "added actions on :strings:mergeDebugResources",
            "custom execution condition on :strings:mergeDebugResources",
            "added actions on :strings:preDebugBuild",
        } <= set(strings["extraWork"]), strings["extraWork"]
        assert not any("Release" in item for item in strings["extraWork"])
        for private in ("private-first-action", "private-condition", "private-last-action", "private-release-action"):
            assert private not in model.read_text()
        app = next(mod for mod in mixed["modules"] if mod["path"] == ":app")
        assert "bytecode instrumentation in :app:transformDebugClassesWithAsm" in app["extraWork"], app["extraWork"]
        assert app["android"]["standardDebugCredentials"] is False
        assert "private-password-fixture" not in model.read_text()
        assert app["effective"]["versionCode"] == 37 and app["android"]["versionCode"] == 1
        assert "versionCodeOffsets" not in app["android"]["splits"]["abi"]
        assert "variant-dependent universal version" in app["effective"]["abiSplitUnsupported"], app["effective"]["abiSplitUnsupported"]
        model.unlink()
        disabled = subprocess.run(command, cwd=root, text=True, capture_output=True, timeout=360,
                                  env=dict(env, TANDOOR_VARIANT="disabled"))
        assert disabled.returncode and "no application has the variant disabled" in disabled.stderr, disabled.stderr
        assert not model.exists()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    check(args.gradle_home.resolve() / "bin/gradle", args.offline)
