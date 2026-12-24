"""Check the real Gradle model without running the app's task graph."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def check(gradle, offline):
    script = Path(__file__).resolve().parents[1] / "import/model.init.gradle"
    with TemporaryDirectory() as folder:
        root = Path(folder)
        model = root / "model.json"
        write(root / "settings.gradle", """\
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "wiring"
include ":app", ":tools", ":shared"
""")
        write(root / "build.gradle", """\
buildscript {
    repositories { google(); mavenCentral() }
    dependencies { classpath "com.android.tools.build:gradle:9.3.2" }
}
""")
        write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        # A project-local compiler plugin masquerading as a routine support JAR.
        # The model must expose the actual file without loading its provider.
        plugin = root / "app/annotations-13.0.jar"
        with ZipFile(plugin, "w") as jar:
            jar.writestr("META-INF/services/org.jetbrains.kotlin.compiler.plugin.CompilerPluginRegistrar",
                         "example.HiddenRegistrar\n")
        helper = root / "app/fixtures/local helper.apk"
        write(helper, "Model only. Do not install.")
        write(root / "app/build.gradle", """\
plugins { id "com.android.application" }
androidComponents.beforeVariants(androidComponents.selector().withBuildType("disabled")) { it.enable = false }
android {
    buildTypes { disabled { initWith debug } }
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
dependencies {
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
        write(root / "tools/build.gradle", """\
def guard = { throw new GradleException("kilnModel executed custom work") }
tasks.register("prepare") { dependsOn "stage" }
tasks.register("stage") { dependsOn "rewrite" }
tasks.register("rewrite") { doLast guard }
tasks.register("finish") { finalizedBy "checkClasses" }
tasks.register("checkClasses") { doLast guard }
tasks.register("releaseOnly") { doLast guard }
tasks.register("unrelated") { doLast guard }
""")
        command = [str(gradle), "kilnModel", "-q", "--no-configuration-cache",
                   "--parallel", "--max-workers=2", "-I", str(script)]
        if offline:
            command.append("--offline")
        subprocess.run(command, cwd=root, check=True, timeout=360,
                       env=dict(os.environ, KILN_MODEL=str(model), KILN_VARIANT="debug"))
        data = json.loads(model.read_text(encoding="utf-8"))
        modules = {mod["path"]: mod for mod in data["modules"]}
        helpers = modules[":app"]["declared"]["androidTestUtil"]
        assert [h.get("files") for h in helpers] == [[str(helper.resolve())]], helpers
        jars = modules[":app"]["tasks"]["kotlin"]["pluginJars"]
        assert plugin.resolve() in [Path(jar).resolve() for jar in jars], jars
        work = modules[":app"]["extraWork"]
        assert "task :tools:rewrite wired to :tools:stage" in work, work
        assert "task :tools:checkClasses wired to :tools:finish" in work, work
        assert not any("releaseOnly" in s or "unrelated" in s for s in work), work
        assert not any(":shared:" in s for s in work), work
        assert not modules[":shared"]["extraWork"], modules[":shared"]["extraWork"]
        model.unlink()
        disabled = subprocess.run(command, cwd=root, text=True, capture_output=True, timeout=360,
                                  env=dict(os.environ, KILN_MODEL=str(model), KILN_VARIANT="disabled"))
        assert disabled.returncode and "no application has the variant disabled" in disabled.stderr, disabled.stderr
        assert not model.exists()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle_home", type=Path)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    check(args.gradle_home.resolve() / "bin/gradle", args.offline)
