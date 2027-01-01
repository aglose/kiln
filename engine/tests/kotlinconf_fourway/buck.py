"""A Buck2 project with the Kotlin rules of its bundled prelude for the generated sources of the race."""
import platform
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory

from .fixture import JUNIT, KOTLIN
from .native import Tool

# The prelude downloads its own compiler and has checksums for a few Kotlin versions, but not for this one:
# sha1, sha256 and size of org.jetbrains.kotlin's JARs on Maven Central. See _KOTLIN_JARS in the prelude's
# toolchains/android/tools/kotlin_utils.bzl, whose error message asks for such a row.
JARS = """
56984a898f10ee35c3456f080506e6e973a3a96f 0a47da865c8597feb66eec64b0fbfa596384f4db806ae00f7667aa92c7407639 984244 jvm-abi-gen
3807dfbd0623e47d131f1ad6936f686506bc67b1 fccf95e531a595c656222ebea9ad35219551c28efbdcdf92bf2eaf3a544f1b55 515727 kotlin-annotation-processing-embeddable
dc8c0427050fc6c4013f3c7c4e8ad5b328beba6d 68077e48da6fe8ebcaf03371eb7e0b0103e75256e8a37f57b60fd8e48d3e6b7a 575956 kotlin-build-tools-api
12c2fdcdd320842a83a6df4c10ddf44b7f765f76 8cc03d8c0021b0794f5b8f4d383081bb9f9a8b0b9b7cdd5de9430a822de4317e 6968393 kotlin-build-tools-impl
96536691f24083c05dc81db67b863b68e1b66371 16f389272d6bfd2a02dde9b2f5b99048de8a55ffa03877accb45ec46fba15b81 59197151 kotlin-compiler-embeddable
1b3932b0430d4c08bf2501ccdb023291e137c2e4 d9d75b3beb706a2b4c2e896e8669d2e30f7229c920c133b7a8ff558dab181129 879051 kotlin-compose-compiler-plugin-embeddable
f038132ff2c8db9a7e3b567f5751fed671d4bfff 08e9ecbf0a46fd02a8e6936d63ec07dead9603c516fbf3658a207e8626666e47 249707 kotlin-daemon-client
7359604094b08e113b916a0c2309e36e0c528574 b0facf48ad2049a2f15af56a65be3f33ba7f1a3574ce5401e54a46ab22f99eb2 917764 kotlin-metadata-jvm
85936c8b9ffee1509be8f481db33399b42ef67cd ab765c9368e133d98b6de21f90c629248733b1a844147d0631321e4a79d8ca75 3954288 kotlin-reflect
d17bbd362b98989e165171b4e5f372d56f71d142 a990932c6a7e24c06da8138f1641366f3ccf6b767c79a703c893e4d198789e21 49331 kotlin-script-runtime
79dede92923d18faac0c7e49539cdbde2691f6c8 6163cdd7e635d01bf9f0329f9b4e7f67bb46454497c235e82d129fee470183a7 1906666 kotlin-stdlib
5028a3cd40ccc1f450cb3fbde6d6c83d2015c955 4dc5ec54a924c0d66d6f918e67aa28a569275a64cdfdaab11061c9eb9bb16b67 89529 kotlin-tooling-core
"""
PLUGIN = ("org/jetbrains/kotlin/kotlin-serialization-compiler-plugin-embeddable/{0}/"
          "kotlin-serialization-compiler-plugin-embeddable-{0}.jar").format(KOTLIN)
PLUGIN_SHA256 = "93b865bf4a2f4c33693a50eed3e5bdcae62adfdde6c7e39aa40624ce23340695"

CONFIG = """[cells]
root = .
prelude = prelude
toolchains = toolchains
none = none
[cell_aliases]
config = prelude
ovr_config = prelude
fbcode = none
fbsource = none
fbandroid = none
buck = none
[external_cells]
prelude = git
[external_cell_prelude]
git_origin = {origin}
commit_hash = {commit}
[parser]
target_platform_detector_spec = target:root//...->prelude//platforms:default target:prelude//...->prelude//platforms:default target:toolchains//...->prelude//platforms:default
[build]
execution_platforms = {platforms}
threads = {threads}
[buck2]
file_watcher = {watcher}
persistent_workers_across_commands = true
persistent_worker_idle_timeout_s = 1800
sqlite_materializer_state = true
sqlite_dep_file_state = true
sqlite_incremental_state = true
defer_write_actions = true
[java]
java_home = {java}
source_level = 21
target_level = 21
[kotlin]
kotlin_version = {kotlin}
"""

# The prelude builds its Kotlin worker with a protoc that it has only for x86_64, and refuses to without such a
# platform. An Apple silicon Mac runs that protoc with Rosetta, so name it as a second local platform there.
ROSETTA = """load("@prelude//platforms:defs.bzl", "execution_platform")
load(":defs.bzl", "platforms")

execution_platform(
    name = "x86_64",
    cpu_configuration = "prelude//cpu:x86_64",
    os_configuration = "prelude//os:macos",
    use_windows_path_separators = False,
)

platforms(name = "platforms", platforms = ["prelude//platforms:default", ":x86_64"])
"""
ROSETTA_RULE = """def _impl(ctx):
    infos = [p[ExecutionPlatformRegistrationInfo] for p in ctx.attrs.platforms]
    return [DefaultInfo(), ExecutionPlatformRegistrationInfo(
        platforms = [x for info in infos for x in info.platforms],
        exec_marker_constraint = infos[0].exec_marker_constraint,
    )]

platforms = rule(impl = _impl, attrs = {"platforms": attrs.list(attrs.dep(providers = [ExecutionPlatformRegistrationInfo]))})
"""


def add_kotlin(text):
    """Add the row for KOTLIN to the prelude's table of compiler JARs."""
    if f'"{KOTLIN}": {{' in text:
        return text
    rows = [line.split() for line in JARS.split("\n") if line]
    jars = "".join(f'        "{name}": _KotlinJar(sha1 = "{sha1}", sha256 = "{sha256}", size_bytes = {size}),\n'
                   for sha1, sha256, size, name in rows)
    text, count = re.subn(r"^_KOTLIN_JARS = \{\n", lambda m: m[0] + f'    "{KOTLIN}": {{\n{jars}    }},\n', text, flags=re.M)
    if count != 1:
        raise ValueError("unknown table of Kotlin JARs in this prelude")
    return text


class Buck2(Tool):
    name = "buck2"
    # Buck2's file events can arrive after the next command on macOS. Hashing the few files of the project is exact.
    watcher = "fs_hash_crawler"

    def _prelude(self):
        """The bundled prelude with that row, as a Git cell: like the bundled one it is immutable and never crawled."""
        folder = self.root.parent / "buck2-prelude"
        git = lambda *a: subprocess.check_output(
            ["git", "-c", "user.name=race", "-c", "user.email=race@localhost", "-c", "commit.gpgsign=false", *a], cwd=folder, text=True).strip()
        if not folder.exists():
            with TemporaryDirectory(dir=self.root.parent) as temp:
                config = "[cells]\nroot = .\nprelude = prelude\n[external_cells]\nprelude = bundled\n"
                for name, text in ((".buckconfig", config), (".buckroot", "")):
                    (self.root.parent / temp / name).write_text(text)
                try:
                    subprocess.run([self.env["BUCK2"], "expand-external-cell", "prelude"], cwd=temp, env=self.env, check=True,
                                   capture_output=True)
                finally:
                    subprocess.run([self.env["BUCK2"], "kill"], cwd=temp, env=self.env, capture_output=True)
                shutil.move(self.root.parent / temp / "prelude", folder)
            table = folder / "toolchains/android/tools/kotlin_utils.bzl"
            table.write_text(add_kotlin(table.read_text()))
            git("init", "-q")
            git("add", "-A", "-f")
            git("commit", "-q", "-m", f"Buck2's bundled prelude with Kotlin {KOTLIN}")
        return folder, git("rev-parse", "HEAD")

    def prepare(self, jars):
        """`jars` maps each library of the project to the locked files of its class path."""
        origin, commit = self._prelude()
        (self.root / ".buckroot").touch()
        (self.root / "none").mkdir()
        (self.root / "none/.buckconfig").touch()
        platforms = "prelude//platforms:default"
        if platform.system() == "Darwin" and platform.machine() == "arm64":
            platforms = "root//platforms:platforms"
            (self.root / "platforms").mkdir()
            (self.root / "platforms/BUCK").write_text(ROSETTA)
            (self.root / "platforms/defs.bzl").write_text(ROSETTA_RULE)
        (self.root / ".buckconfig").write_text(CONFIG.format(
            platforms=platforms, origin=origin.as_uri(), commit=commit, java=self.env["JAVA_HOME"], kotlin=KOTLIN, threads=self.threads, watcher=self.watcher))
        toolchains = self.root / "toolchains"
        toolchains.mkdir()
        (toolchains / ".buckconfig").touch()
        (toolchains / "BUCK").write_text(
            'load("@prelude//toolchains:demo.bzl", "system_demo_toolchains")\n\nsystem_demo_toolchains()\n')
        text = [f'prebuilt_jar(name = "{j.stem}", binary_jar = "{j.relative_to(self.root)}", visibility = ["PUBLIC"])' for j in
                sorted({j for files in jars.values() for j in files})]
        text += [f'remote_file(name = "serialization.jar", out = "serialization.jar", url = "https://repo.maven.apache.org/maven2/{PLUGIN}",'
                 f' sha256 = "{PLUGIN_SHA256}", visibility = ["PUBLIC"])']
        (self.root / "BUCK").write_text("\n".join([*text, ""]))
        for m in self.project.modules:
            deps = [f"//{d}:{d}" for d in m.deps] + sorted({f"//:{j.stem}" for x in m.libraries for j in jars[x]})
            quoted = lambda names: str(names).replace("'", '"')
            arguments = [f"-module-name={m.module_name}"] if m.common else []
            text = ["kotlin_library(", f'    name = "{m.name}",', f'    srcs = glob(["{m.main.removeprefix(m.name + "/")}/**/*.kt"]),',
                    f"    deps = {quoted(deps)},", '    visibility = ["PUBLIC"],']
            text += ['    kotlin_compiler_plugins = [("//:serialization.jar", {})],'] if m.serialization else []
            text += [f"    extra_kotlinc_arguments = {quoted(arguments)},"] if arguments else []
            text += [")"]
            if m.tests:
                tests = [f":{m.name}", *deps, *(f"//:{j.stem}" for j in jars[JUNIT])]
                text += ["kotlin_test(", '    name = "test",', '    srcs = glob(["src/test/kotlin/**/*.kt"]),', f"    deps = {quoted(tests)},", ")"]
            (self.root / m.name / "BUCK").write_text("\n".join([*text, ""]))

    def command(self, job):
        verb, targets = ("test", [f"//{self.project.target(job)}:test"]) if job == "test" else ("build", self.targets(job))
        return [self.env["BUCK2"], verb, *targets, "--local-only", "-j", str(self.threads), "--console=simplenotty"]

    def stop(self):
        return [self.env["BUCK2"], "kill"]

    def check(self, job, stdout):
        self.output = stdout
        return [line.split("] ", 1)[-1] for line in stdout.splitlines() if "Commands:" in line]

    def classes(self, name, job):
        jar, = self.root.glob(f"buck-out/v2/art/root/*/{name}/__{name}__/jar/{name}.jar")
        return jar

    def tests(self):
        if "Pass 1. Fail 0. Timeout 0. Fatal 0. Skip 0." not in self.output:
            raise ValueError("Buck2 did not pass exactly one test")
        return re.findall(r'<test name="(\w+)" success="true"', self.output)
