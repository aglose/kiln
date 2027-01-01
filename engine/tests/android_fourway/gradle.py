"""Gradle's adapter: the newest stable Android plugin with the daemon, parallel projects and the configuration cache."""
from pathlib import Path
import shutil

from fixture import (ANDROID_GRADLE, BUILD_TOOLS, COMPILE_SDK, KOTLIN, LIBRARIES, MIN_SDK, MODULES, REPOSITORIES, TEST_CLASS,
                     TEST_MODULE, write)

# The two that engine/tests/local_race.py compares: what a new project has, and one large heap with the Kotlin compiler in it.
HEAPS = {
    "project": ["org.gradle.jvmargs=-Xmx4g -XX:+UseParallelGC -Dfile.encoding=UTF-8"],
    "6g": ["org.gradle.jvmargs=-Xmx6g -XX:+UseParallelGC -XX:ReservedCodeCacheSize=512m -Dfile.encoding=UTF-8",
           "kotlin.compiler.execution.strategy=in-process"],
}


def build_files(root, threads, heap):
    repositories = f'''google()
        maven("{REPOSITORIES["mavenCentral"]}")'''
    write(root / "settings.gradle.kts", f'''pluginManagement {{
    repositories {{
        {repositories}
        gradlePluginPortal()
    }}
}}
dependencyResolutionManagement {{
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {{
        {repositories}
    }}
}}
rootProject.name = "race"
include({", ".join(f'":{name}"' for name in MODULES)})
''')
    write(root / "build.gradle.kts", f'''plugins {{
    id("com.android.application") version "{ANDROID_GRADLE}" apply false
    id("com.android.library") version "{ANDROID_GRADLE}" apply false
    id("org.jetbrains.kotlin.jvm") version "{KOTLIN}" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "{KOTLIN}" apply false
}}
''')
    write(root / "gradle.properties", "\n".join([
        *HEAPS[heap], "org.gradle.daemon=true", "org.gradle.parallel=true", "org.gradle.caching=false",
        "org.gradle.configuration-cache=true", "org.gradle.configuration-cache.parallel=true", f"org.gradle.workers.max={threads}",
        # With file watching, edits made while macOS delivers file events late were missed and the old APK came back.
        # It takes as long without: about 0.7 s for an app string either way.
        "org.gradle.vfs.watch=false", "kotlin.incremental=true", "android.useAndroidX=true"]) + "\n")
    for name, module in MODULES.items():
        plugins = [{"jvm": "org.jetbrains.kotlin.jvm", "app": "com.android.application"}.get(module["kind"], "com.android.library")]
        if module["kind"] in ("app", "compose"):
            plugins.append("org.jetbrains.kotlin.plugin.compose")
        java = "sourceCompatibility = JavaVersion.VERSION_11\n        targetCompatibility = JavaVersion.VERSION_11"
        if module["kind"] == "jvm":
            body = f"java {{\n        {java}\n}}"
        else:
            app = f'''
        applicationId = "race.app"
        targetSdk = {COMPILE_SDK}
        versionCode = 1
        versionName = "1"''' if name == "app" else ""
            body = f'''android {{
    namespace = "{module["namespace"]}"
    compileSdk = {COMPILE_SDK}
    buildToolsVersion = "{BUILD_TOOLS}"
    defaultConfig {{
        minSdk = {MIN_SDK}{app}
    }}
    compileOptions {{
        {java}
    }}
}}'''
        deps = [f'implementation(project(":{d}"))' for d in module["deps"]]
        deps += [f'implementation("{LIBRARIES[n]}")' for n in module["libraries"]]
        deps += [f'testImplementation("{LIBRARIES[n]}")' for n in module["tests"]]
        write(root / name / "build.gradle.kts", "plugins {\n" + "".join(f'    id("{p}")\n' for p in plugins) + f'''}}

{body}

kotlin {{
    compilerOptions {{
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_11)
    }}
}}

dependencies {{
''' + "".join(f"    {d}\n" for d in deps) + "}\n")


class Gradle:
    name = "gradle"

    def __init__(self, root, env, heap):
        self.root, self.tool, self.offline = root, env["GRADLE"], False
        self.config = dict(android_plugin=ANDROID_GRADLE, heap=heap, properties=(root / "gradle.properties").read_text().splitlines())

    def command(self, job):
        task = [f":{TEST_MODULE}:test", "--tests", TEST_CLASS] if job == "test" else [":app:assembleDebug"]
        return [self.tool, "--console=plain", "--no-scan", *(["--offline"] if self.offline else []), *task]

    def apk(self):
        return self.root / "app/build/outputs/apk/debug/app-debug.apk"

    def test_xml(self):
        return self.root / TEST_MODULE / "build/test-results/test"

    def clean(self):
        """What `gradle clean` deletes."""
        for module in MODULES:
            shutil.rmtree(self.root / module / "build")

    def stop(self):
        # Stops daemons of this Gradle version in this GRADLE_USER_HOME only, which race.py keeps private.
        return [self.tool, "--stop"]


def prepare(root, env):
    heap = env.get("RACE_GRADLE_HEAP", "6g")
    build_files(root, env["RACE_THREADS"], heap)
    return Gradle(root, env, heap)
