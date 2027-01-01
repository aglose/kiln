"""Bazel's adapter, with the official rules_android and rules_kotlin and their flags for fast local edits."""
import json
import os
from pathlib import Path
import platform
import re
import shutil

from fixture import BUILD_TOOLS, COMPILE_SDK, KOTLIN, MIN_SDK, MODULES, TEST_CLASS, TEST_MODULE, library_ids, write

VERSION = "9.4.0"
RULES_ANDROID, RULES_KOTLIN = "0.8.3", "2.5.0"
COMPOSE_SHA256 = "87ae69f0b3da5958805363f61d2ef6f5442ee352d5b1a60bdcde2c7b0292e8c8"
MIRROR = "https://maven-central.storage-download.googleapis.com/maven2/org/jetbrains/kotlin/kotlin-compose-compiler-plugin"

MODULE = f'''module(name = "race")

bazel_dep(name = "rules_java", version = "10.0.0")
bazel_dep(name = "rules_kotlin", version = "{RULES_KOTLIN}")
bazel_dep(name = "rules_android", version = "{RULES_ANDROID}")
bazel_dep(name = "protobuf", version = "33.4", repo_name = "com_google_protobuf")

remote_android_extensions = use_extension("@rules_android//bzlmod_extensions:android_extensions.bzl", "remote_android_tools_extensions")
use_repo(remote_android_extensions, "android_tools")

sdk = use_extension("@rules_android//rules/android_sdk_repository:rule.bzl", "android_sdk_repository_extension")
sdk.configure(api_level = {COMPILE_SDK}, build_tools_version = "{BUILD_TOOLS}")
use_repo(sdk, "androidsdk")
register_toolchains("@androidsdk//:sdk-toolchain", "@androidsdk//:all")

register_toolchains("//:kotlin_toolchain")

http_file = use_repo_rule("@bazel_tools//tools/build_defs/repo:http.bzl", "http_file")
http_file(
    name = "compose_compiler",
    downloaded_file_path = "compose.jar",
    sha256 = "{COMPOSE_SHA256}",
    url = "{MIRROR}/{KOTLIN}/kotlin-compose-compiler-plugin-{KOTLIN}.jar",
)
'''

# ABI jars, so that a body edit stops at its module, and multiplex workers.
ROOT = '''load("@rules_java//java:defs.bzl", "java_import")
load("@rules_kotlin//kotlin:core.bzl", "define_kt_toolchain", "kt_compiler_plugin")

define_kt_toolchain(
    name = "kotlin_toolchain",
    jvm_target = "11",
    experimental_use_abi_jars = True,
    experimental_remove_private_classes_in_abi_jars = True,
    experimental_remove_debug_info_in_abi_jars = True,
    experimental_multiplex_workers = True,
    builder_args = ["--jvm_flag=-XX:ReservedCodeCacheSize=512m", "--jvm_flag=-XX:+UseParallelGC"],
)

java_import(name = "compose_jar", jars = ["@compose_compiler//file"])

kt_compiler_plugin(
    name = "compose",
    id = "androidx.compose.compiler",
    visibility = ["//visibility:public"],
    deps = [":compose_jar"],
)
'''


def rc(root, env):
    """The flags go to .bazelrc, as in a real project. Everything from rules_android's own file for workers is included."""
    threads = env["RACE_THREADS"]
    workers = ["AaptPackage", "AndroidResourceParser", "AndroidResourceValidator", "AndroidResourceCompiler", "RClassGenerator",
               "AndroidResourceLink", "AndroidAapt2", "AndroidAssetMerger", "AndroidResourceMerger", "AndroidCompiledResourceMerger",
               "ManifestMerger", "AndroidManifestMerger", "AARGenerator", "Desugar", "DexBuilder", "KotlinCompile", "Javac"]
    lines = [
        f"common --repository_cache={env['BAZEL_REPOSITORY_CACHE']}",
        "common --downloader_config=downloader.cfg",
        "common --enable_platform_specific_config",
        "common --java_language_version=17 --tool_java_language_version=17",
        "common --java_runtime_version=local_jdk --tool_java_runtime_version=local_jdk",
        "common:macos --cxxopt=-std=c++17 --host_cxxopt=-std=c++17",
        "common:linux --cxxopt=-std=c++17 --host_cxxopt=-std=c++17",
        "common --@com_google_protobuf//bazel/toolchains:prefer_prebuilt_protoc",
        f"build --jobs={threads}",
        # No sandbox and no remote or disk cache. Java tools run in persistent multiplex workers.
        "build --spawn_strategy=worker,local --disk_cache= --remote_cache=",
        # On macOS it answered two of four edits without building them.
        *(["common --watchfs"] if platform.system() == "Linux" else []),
        # Each kind of worker is a JVM of its own. On 8 GiB all of them do not fit, so Bazel stops idle ones above this.
        *(["startup --host_jvm_args=-Xmx1g", "build --experimental_total_worker_memory_limit_mb=4000 --experimental_shrink_worker_pool"]
          if threads == "2" else []),
        # Only tools are built by genrules. Without the sandbox they do not find their runfiles.
        "build --strategy=Genrule=sandboxed",
        *(f"build --strategy={name}=worker" for name in workers),
        *(f"build --modify_execution_info={name}=+supports-multiplex-workers" for name in workers if name not in ("KotlinCompile", "Javac")),
        "build --internal_persistent_busybox_tools --internal_persistent_multiplex_busybox_tools",
        "build --internal_persistent_android_dex_desugar --internal_persistent_multiplex_android_dex_desugar",
        "build --@rules_kotlin//kotlin/settings:experimental_prune_transitive_deps=True",
        "build --apk_signing_method=v2 --nodesugar_java8_libs",
        f"build --repo_env=ANDROID_HOME={env['ANDROID_HOME']}",
        "test --test_output=errors --strategy=TestRunner=local",
    ]
    write(root / ".bazelrc", "\n".join(lines) + "\n")


def target(identifier):
    return re.sub(r"[^a-z0-9]+", "_", identifier.rsplit(":", 1)[0].lower())


def libraries(root):
    rows = json.loads((root / "third_party/libraries.json").read_text())
    text = ['load("@rules_android//rules:rules.bzl", "aar_import")', 'load("@rules_java//java:defs.bzl", "java_import", "java_library")',
            'package(default_visibility = ["//visibility:public"])']
    for row in rows:
        name, file = target(row["id"]), row["file"].removeprefix("third_party/")
        deps = json.dumps([f":{target(d)}" for d in row["deps"]])
        if row["id"].startswith("org.jetbrains.kotlin:kotlin-stdlib:"):
            # The same JAR comes with the Kotlin toolchain. A second copy would be packaged twice.
            exports = json.dumps(["@rules_kotlin//kotlin/compiler:kotlin-stdlib", *(f":{target(d)}" for d in row["deps"])])
            text.append(f'java_library(name = "{name}", exports = {exports})')
        elif file.endswith(".aar"):
            # androidx.core names members of API 36.1. The other tools do not check libraries for that either.
            text.append(f'aar_import(name = "{name}", aar = "{file}", deps = {deps}, exports = {deps}, '
                        'tags = ["incomplete-deps-this-may-cause-runtime-errors"])')
        else:
            text.append(f'java_import(name = "{name}", jars = ["{file}"], deps = {deps}, exports = {deps})')
    write(root / "third_party/BUILD.bazel", "\n\n".join(text) + "\n")
    return rows


def build_files(root):
    write(root / ".bazelversion", VERSION + "\n")
    write(root / "MODULE.bazel", MODULE)
    write(root / "BUILD.bazel", ROOT)
    # Maven Central limits how much one address may download. Checksums stay those of the rules' own lock files.
    write(root / "downloader.cfg", "".join(
        f"rewrite {host}/maven2/(.*) maven-central.storage-download.googleapis.com/maven2/$1\n" for host in ("repo1.maven.org", "repo.maven.apache.org")))
    rows = libraries(root)
    for name, module in MODULES.items():
        deps = [f"//{d}" for d in module["deps"]] + [f"//third_party:{target(i)}" for i in library_ids(module["libraries"], rows)]
        common = f'    srcs = glob(["src/main/kotlin/**/*.kt"]),\n    deps = {json.dumps(deps)},\n    visibility = ["//visibility:public"],\n'
        if module["kind"] == "jvm":
            text = f'load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library", "kt_jvm_test")\n\nkt_jvm_library(\n    name = "{name}",\n{common})\n'
            if name == TEST_MODULE:
                junit, = library_ids(["junit"], rows)
                text += f'''
kt_jvm_test(
    name = "test",
    size = "small",
    srcs = glob(["src/test/kotlin/**/*.kt"]),
    test_class = "{TEST_CLASS}",
    deps = [":{name}", "//third_party:{target(junit)}"],
)
'''
        else:
            plugins = '    plugins = ["//:compose"],\n' if module["kind"] in ("app", "compose") else ""
            library = "app_lib" if name == "app" else name
            text = f'''load("@rules_android//rules:rules.bzl", "android_binary")
load("@rules_kotlin//kotlin:android.bzl", "kt_android_library")

kt_android_library(
    name = "{library}",
    custom_package = "{module["namespace"]}",
    manifest = "src/main/AndroidManifest.xml",
    resource_files = glob(["src/main/res/**"]),
{plugins}{common})
'''
            if name == "app":
                text += f'''
android_binary(
    name = "app",
    custom_package = "race.app",
    manifest = "src/main/AndroidManifest.xml",
    manifest_values = {{
        "applicationId": "race.app",
        "minSdkVersion": "{MIN_SDK}",
        "targetSdkVersion": "{COMPILE_SDK}",
        "versionCode": "1",
        "versionName": "1",
    }},
    incremental_dexing = 1,
    deps = [":app_lib"],
)
'''
        write(root / name / "BUILD.bazel", text)


class Bazel:
    name = "bazel"
    config = dict(bazel=VERSION, rules_android=RULES_ANDROID, rules_kotlin=RULES_KOTLIN)

    def __init__(self, root, env):
        self.root = root
        self.bazel = [env["BAZEL"], "--nosystem_rc", "--nohome_rc", f"--output_base={root.parent / 'bazel-base'}"]
        self.config = dict(self.config, bazelrc=[line.replace(str(Path.home()), "~") for line in (root / ".bazelrc").read_text().splitlines()])

    def command(self, job):
        return [*self.bazel, *(["test", f"//{TEST_MODULE}:test"] if job == "test" else ["build", "//app:app.apk"])]

    def apk(self):
        return self.root / "bazel-bin/app/app.apk"

    def test_xml(self):
        return self.root / f"bazel-testlogs/{TEST_MODULE}/test/test.xml"

    def clean(self):
        """`bazel clean` would also delete the Android tools and converted libraries, which the other tools keep.
        Bazel sees that these files are gone and runs their actions again."""
        out = Path(os.path.realpath(self.root / "bazel-out"))
        for configuration in out.iterdir():
            if "-exec" in configuration.name or not (configuration / "bin").is_dir():
                continue
            for module in MODULES:
                shutil.rmtree(configuration / "bin" / module, onerror=writable)

    def stop(self):
        return [*self.bazel, "shutdown"]


def writable(function, path, error):
    """Outputs of actions are read-only, and some configurations lack some modules."""
    if isinstance(error[1], FileNotFoundError):
        return
    os.chmod(os.path.dirname(path), 0o755)
    function(path)


def prepare(root, env):
    build_files(root)
    rc(root, env)
    return Bazel(root, env)
