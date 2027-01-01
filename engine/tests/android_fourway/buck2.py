"""Buck2's adapter: the prelude's android_binary, android_library, android_resource, kotlin_library and kotlin_test.

Everything that builds comes from the prelude inside the pinned Buck2. Three things are ours, because the prelude lacks them or leaves them out:
- checksums for Kotlin 2.5.0, one more row in the prelude's own table (`KOTLIN_JARS`). Its rules are not changed.
- an x86-64 execution platform. The prelude builds its tools with an x86-64 protoc only; on Apple silicon that needs Rosetta 2.
- the desugar classpath view, a tool of the prelude that its open-source toolchain does not connect. With it, a changed
  signature converts to dex only the modules that refer to it.
The matching tool for Kotlin compiles, `dep-tracker`, is not published (kosabi/DEP_FILES.md in the prelude), so a changed
signature starts the compiler for every module above it; the incremental compiler then finds nothing to do in most.
"""
import json
from pathlib import Path
import platform
import subprocess

from fixture import BUILD_TOOLS, COMPILE_SDK, KOTLIN, MIN_SDK, MODULES, TEST_MODULE, library_ids, write

# `buck2 --version`. GitHub keeps only the releases of the 1st and 15th for good, so Linux gets the one after the Mac's:
# https://github.com/facebook/buck2/releases/download/2027-01-01/buck2-x86_64-unknown-linux-musl.zst
# sha256 bfeb0c7e8501e81a5937743258983ddee12e516b571708a49c0c589ab5fc019c. No Linux build has run yet: a Mac only analysed
# this app for a Linux host, with the Mac's version.
VERSIONS = {"Darwin": "2026-12-25-4feec86538bed662b924799efbdfae371fe2d3cf", "Linux": "2027-01-01-54f31e110b1148b4b6494e076cf0fa49b7851db5"}
VERSION = VERSIONS[platform.system()]
# Maven Central's JARs of Kotlin 2.5.0: sha1, sha256, size.
KOTLIN_JARS = {
    "jvm-abi-gen": ("56984a898f10ee35c3456f080506e6e973a3a96f", "0a47da865c8597feb66eec64b0fbfa596384f4db806ae00f7667aa92c7407639", 984244),
    "kotlin-annotation-processing-embeddable": ("3807dfbd0623e47d131f1ad6936f686506bc67b1", "fccf95e531a595c656222ebea9ad35219551c28efbdcdf92bf2eaf3a544f1b55", 515727),
    "kotlin-build-tools-api": ("dc8c0427050fc6c4013f3c7c4e8ad5b328beba6d", "68077e48da6fe8ebcaf03371eb7e0b0103e75256e8a37f57b60fd8e48d3e6b7a", 575956),
    "kotlin-build-tools-impl": ("12c2fdcdd320842a83a6df4c10ddf44b7f765f76", "8cc03d8c0021b0794f5b8f4d383081bb9f9a8b0b9b7cdd5de9430a822de4317e", 6968393),
    "kotlin-compiler-embeddable": ("96536691f24083c05dc81db67b863b68e1b66371", "16f389272d6bfd2a02dde9b2f5b99048de8a55ffa03877accb45ec46fba15b81", 59197151),
    "kotlin-compose-compiler-plugin-embeddable": ("1b3932b0430d4c08bf2501ccdb023291e137c2e4", "d9d75b3beb706a2b4c2e896e8669d2e30f7229c920c133b7a8ff558dab181129", 879051),
    "kotlin-daemon-client": ("f038132ff2c8db9a7e3b567f5751fed671d4bfff", "08e9ecbf0a46fd02a8e6936d63ec07dead9603c516fbf3658a207e8626666e47", 249707),
    "kotlin-metadata-jvm": ("7359604094b08e113b916a0c2309e36e0c528574", "b0facf48ad2049a2f15af56a65be3f33ba7f1a3574ce5401e54a46ab22f99eb2", 917764),
    "kotlin-reflect": ("85936c8b9ffee1509be8f481db33399b42ef67cd", "ab765c9368e133d98b6de21f90c629248733b1a844147d0631321e4a79d8ca75", 3954288),
    "kotlin-script-runtime": ("d17bbd362b98989e165171b4e5f372d56f71d142", "a990932c6a7e24c06da8138f1641366f3ccf6b767c79a703c893e4d198789e21", 49331),
    "kotlin-stdlib": ("79dede92923d18faac0c7e49539cdbde2691f6c8", "6163cdd7e635d01bf9f0329f9b4e7f67bb46454497c235e82d129fee470183a7", 1906666),
    "kotlin-tooling-core": ("5028a3cd40ccc1f450cb3fbde6d6c83d2015c955", "4dc5ec54a924c0d66d6f918e67aa28a569275a64cdfdaab11061c9eb9bb16b67", 89529),
}
COMPOSE = '={"//third_party:compose": {}}'
CLEANS = 64  # Clean builds that one project can have

PLATFORMS = '''load("@prelude//cfg/exec_platform:marker.bzl", "get_exec_platform_marker")

def _impl(ctx):
    return [DefaultInfo(), ExecutionPlatformRegistrationInfo(
        platforms = [dep[ExecutionPlatformInfo] for dep in ctx.attrs.platforms],
        exec_marker_constraint = get_exec_platform_marker(),
    )]

execution_platforms = rule(impl = _impl, attrs = {"platforms": attrs.list(attrs.dep(providers = [ExecutionPlatformInfo]))})
'''
PLATFORMS_BUCK = f'''load("@prelude//platforms:defs.bzl", "execution_platform", "host_configuration")
load(":defs.bzl", "execution_platforms")

execution_platform(
    name = "x86_64",
    cpu_configuration = "prelude//cpu:x86_64",
    os_configuration = host_configuration.os,
    use_windows_path_separators = False,
)

execution_platforms(name = "execution", platforms = ["prelude//platforms:default", ":x86_64"])

# One target platform per clean build. They differ in a constraint that nothing reads. See Buck2.clean().
constraint_setting(name = "clean")

[constraint_value(name = "clean-value-%d" % n, constraint_setting = ":clean") for n in range({CLEANS})]

[platform(
    name = "clean-%d" % n,
    constraint_values = [":clean-value-%d" % n, "prelude//android/constraints:pre_dex_desugar_classpath_view[enabled]"],
    deps = ["prelude//platforms:default"],
    visibility = ["PUBLIC"],
) for n in range({CLEANS})]
'''


DEX = '''load("@prelude//java:dex_toolchain.bzl", "DexToolchainInfo")

def _impl(ctx):
    base = ctx.attrs.base[DexToolchainInfo]
    fields = {name: getattr(base, name) for name in ["android_jar", "class_ref_counts", "d8_command", "desugared_library_jars", "l8_command"]}
    return [DefaultInfo(), DexToolchainInfo(desugar_classpath_view_command = ctx.attrs.view, **fields)]

dex_with_view = rule(
    impl = _impl,
    attrs = {"base": attrs.toolchain_dep(providers = [DexToolchainInfo]), "view": attrs.exec_dep(providers = [RunInfo])},
    is_toolchain_rule = True,
)
'''
DEX_BUCK = '''load(":demo.bzl", "system_demo_toolchains")
load(":dex.bzl", "dex_with_view")

system_demo_toolchains()

dex_with_view(
    name = "dex",
    base = ":dex_base",
    view = "prelude//toolchains/android/src/com/facebook/buck/android/dex/desugarclasspath:desugar_classpath_view_binary",
    visibility = ["PUBLIC"],
)
'''


def config(root, env, prelude):
    write(root / ".buckconfig", f'''[cells]
root = .
prelude = prelude
toolchains = toolchains
none = none
[cell_aliases]
config = prelude
ovr_config = prelude
fbcode = none
fbsource = none
fbcode_macros = none
buck = none
[external_cells]
prelude = {prelude}
[build]
execution_platforms = root//platforms:execution
[buck2]
# The crawler reads every source file before each build. `notify`, the default, and Watchman are quicker on an idle Mac, but
# both have missed edits there and returned the old APK.
file_watcher = {"notify" if platform.system() == "Linux" else "fs_hash_crawler"}
# The same compiler JVMs serve all builds. Finished actions survive a restart of the daemon.
persistent_workers_across_commands = true
sqlite_materializer_state = true
sqlite_dep_file_state = true
sqlite_incremental_state = true
[java]
java_home = {env["JAVA_HOME"]}
source_level = 11
target_level = 11
[kotlin]
kotlin_version = {KOTLIN}
[android]
sdk_path = {env["ANDROID_HOME"]}
build_tools_version = {BUILD_TOOLS}
compile_sdk_version = android-{COMPILE_SDK}
# An edit merges its dex shard again. The default of 12 MiB makes this the slowest step of an edit.
secondary_dex_weight_limit = {2 * 1024 * 1024}
''')


def add_kotlin(table):
    """The prelude's table of Kotlin JARs with a row for KOTLIN."""
    start = "_KOTLIN_JARS = {\n"
    if table.count(start) != 1 or f'"{KOTLIN}": {{' in table:
        raise ValueError("unexpected prelude: kotlin_utils.bzl")
    jars = "".join(f'        "{name}": _KotlinJar(sha1 = "{sha1}", sha256 = "{sha256}", size_bytes = {size}),\n'
                   for name, (sha1, sha256, size) in KOTLIN_JARS.items())
    return table.replace(start, f'{start}    "{KOTLIN}": {{\n{jars}    }},\n')


def rule(kind, **attributes):
    """A target. Values are JSON, which is also Starlark for strings, numbers and lists. Code starts with `=`."""
    def value(v):
        return "True" if v is True else v[1:] if isinstance(v, str) and v.startswith("=") else json.dumps(v)
    return f"{kind}(\n" + "".join(f"    {k} = {value(v)},\n" for k, v in attributes.items() if v) + ")\n"


def target(identifier):
    return identifier.rsplit(":", 1)[0].replace(":", ".")


def build_files(root):
    public = ["PUBLIC"]
    rows = json.loads((root / "third_party/libraries.json").read_text())
    text = [rule("remote_file", name="compose.jar", sha1=KOTLIN_JARS["kotlin-compose-compiler-plugin-embeddable"][0],
                 url=f"mvn:org.jetbrains.kotlin:kotlin-compose-compiler-plugin-embeddable:jar:{KOTLIN}"),
            rule("prebuilt_jar", name="compose", binary_jar=":compose.jar", visibility=public)]
    for row in rows:
        file = row["file"].removeprefix("third_party/")
        kind, source = ("android_prebuilt_aar", "aar") if file.endswith(".aar") else ("prebuilt_jar", "binary_jar")
        text.append(rule(kind, name=target(row["id"]), **{source: file}, deps=[f":{target(d)}" for d in row["deps"]], visibility=public))
    write(root / "third_party/BUCK", "\n".join(text))
    write(root / "platforms/defs.bzl", PLATFORMS)
    write(root / "platforms/BUCK", PLATFORMS_BUCK)
    # "Most real projects should copy/paste the implementation to configure them", says the prelude about these toolchains.
    demo = (root / "prelude/toolchains/demo.bzl").read_text()
    if demo.count('name = "dex",') != 1:
        raise ValueError("unexpected prelude: demo.bzl")
    write(root / "toolchains/demo.bzl", demo.replace('name = "dex",', 'name = "dex_base",'))
    write(root / "toolchains/dex.bzl", DEX)
    write(root / "toolchains/BUCK", DEX_BUCK)
    libraries = lambda names: [f"//third_party:{target(i)}" for i in library_ids(names, rows)]
    for name, module in MODULES.items():
        common = dict(srcs='=glob(["src/main/kotlin/**/*.kt"])', visibility=public)
        deps = [f"//{d}:{d}" for d in module["deps"]] + libraries(module["libraries"])
        if module["kind"] == "jvm":
            text = [rule("kotlin_library", name=name, deps=deps, **common)]
        else:
            # A module's R has its own resources only, as in the other tools.
            text = [rule("android_resource", name="res", package=module["namespace"], res="src/main/res", visibility=public),
                    rule("android_library", name="lib" if name == "app" else name, language="KOTLIN", deps=[":res", *deps],
                         kotlin_compiler_plugins="" if module["kind"] == "android" else COMPOSE, **common)]
        if module["tests"]:
            text.append(rule("kotlin_test", name="test", srcs='=glob(["src/test/kotlin/**/*.kt"])', deps=[f":{name}", *libraries(module["tests"])]))
        if name == "app":
            text += [rule("keystore", name="debug", store="debug.keystore", properties="debug.keystore.properties", visibility=public),
                     rule("android_binary", name="app", deps=[":lib"], **binary("race.app", "src/main/AndroidManifest.xml", ":debug"))]
        write(root / name / "BUCK", "\n".join(text))
    # What a clean build may keep: the converted libraries, and the toolchains as an app and a test use them. See Buck2.clean().
    write(root / "libraries/AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android"/>\n')
    write(root / "libraries/res/values/strings.xml", '<resources><string name="plain">plain</string></resources>\n')
    write(root / "libraries/Plain.kt", "package race.libraries\n\nfun plain(): Int = R.string.plain\n")
    write(root / "libraries/PlainTest.kt", "class PlainTest {\n    @org.junit.Test\n    fun plain() = Unit\n}\n")
    write(root / "libraries/BUCK", "\n".join([
        rule("android_resource", name="res", package="race.libraries", res="res"),
        rule("android_library", name="lib", srcs=["Plain.kt"], language="KOTLIN", kotlin_compiler_plugins=COMPOSE,
             deps=[":res", *libraries(MODULES["app"]["libraries"])]),
        rule("android_binary", name="libraries", deps=[":lib"], **binary("race.libraries", "AndroidManifest.xml", "//app:debug")),
        rule("kotlin_test", name="test", srcs=["PlainTest.kt"], deps=libraries(MODULES[TEST_MODULE]["libraries"] + MODULES[TEST_MODULE]["tests"]))]))


def binary(package, manifest, keystore):
    return dict(manifest_skeleton=manifest, keystore=keystore, min_sdk_version=MIN_SDK, use_split_dex=True, cpu_filters=["arm64"],
                manifest_entries="=" + json.dumps(dict(
                    namespace=package, min_sdk_version=MIN_SDK, target_sdk_version=COMPILE_SDK, version_code=1, version_name="1",
                    debug_mode=1)).replace('"debug_mode": 1', '"debug_mode": True'))


class Buck2:
    name = "buck2"

    def __init__(self, root, env):
        self.root, self.env, self.number = root, env, 0
        self.config = dict(buck2=VERSION, prelude="bundled, with a row for Kotlin 2.5.0",
                           buckconfig=[line.replace(str(Path.home()), "~") for line in (root / ".buckconfig").read_text().splitlines()])

    def options(self):
        return ["--target-platforms", f"//platforms:clean-{self.number}", "--local-only", "-j", self.env["RACE_THREADS"]]

    def command(self, job):
        if job == "test":
            return [self.env["BUCK2"], "test", *self.options(), f"//{TEST_MODULE}:test"]
        return [self.env["BUCK2"], "build", *self.options(), "//app:app", "--out", str(self.apk())]

    def apk(self):
        return self.root.parent / f"{self.root.name}-app.apk"

    def clean(self):
        """`buck2 clean` would also delete the prelude's tools and the converted libraries, which the other tools keep, and its
        daemon does not notice outputs that are deleted by hand. So a clean build is one for a target platform that was never built.
        The libraries and a tiny app and test are built for that platform here, outside the timer. The tools are built for the
        execution platform."""
        self.number += 1
        self.apk().unlink(missing_ok=True)
        for job, target in (("build", "//libraries:libraries"), ("test", "//libraries:test")):
            self.run(job, *self.options(), target)

    def run(self, *arguments):
        done = subprocess.run([self.env["BUCK2"], *arguments], cwd=self.root, env=self.env, text=True, capture_output=True)
        if done.returncode:
            raise ValueError(f"buck2 {arguments[0]}:\n{done.stderr[-8000:]}")
        return done.stdout

    def stop(self):
        return [self.env["BUCK2"], "kill"]


def prepare(root, env):
    version = subprocess.check_output([env["BUCK2"], "--version"], env=env, text=True).split()[1]
    if version != VERSION:
        raise ValueError(f"expected Buck2 {VERSION}, not {version}")
    write(root / ".buckroot", "")
    # Copy the prelude out of the Buck2 binary, and add the row.
    config(root, env, "bundled")
    subprocess.run([env["BUCK2"], "expand-external-cell", "prelude"], cwd=root, env=env, check=True, capture_output=True)
    subprocess.run([env["BUCK2"], "kill"], cwd=root, env=env, check=True, capture_output=True)
    config(root, env, "disabled")
    table = root / "prelude/toolchains/android/tools/kotlin_utils.bzl"
    table.write_text(add_kotlin(table.read_text()))
    build_files(root)
    keytool = ["keytool", "-genkeypair", "-keystore", root / "app/debug.keystore", "-storetype", "PKCS12", "-storepass", "android", "-keypass",
               "android", "-alias", "androiddebugkey", "-keyalg", "RSA", "-validity", "10000", "-dname", "CN=Android Debug,O=Android,C=US"]
    subprocess.run([Path(env["JAVA_HOME"]) / "bin" / keytool[0], *keytool[1:]], env=env, check=True, capture_output=True)
    write(root / "app/debug.keystore.properties",
          "key.alias=androiddebugkey\nkey.store.password=android\nkey.alias.password=android\n")
    return Buck2(root, env)
