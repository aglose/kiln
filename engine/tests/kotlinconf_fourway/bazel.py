"""A Bazel workspace with the official rules_kotlin for the generated sources of the race."""
from .native import Tool, passed

BAZEL = "9.4.0"
RULES_KOTLIN = "2.5.0"  # its default compiler is Kotlin 2.5.0
RULES_JAVA = "9.9.0"

MODULE = f'''module(name = "fourway")
bazel_dep(name = "rules_kotlin", version = "{RULES_KOTLIN}")
bazel_dep(name = "rules_java", version = "{RULES_JAVA}")
register_toolchains("//:kotlin")
'''

# The ABI and class path settings are those that rules_kotlin offers against needless recompiles.
ROOT = '''load("@rules_kotlin//kotlin:core.bzl", "define_kt_toolchain", "kt_compiler_plugin", "kt_kotlinc_options")
load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_import")

package(default_visibility = ["//visibility:public"])

# rules_kotlin compiles lambdas to classes by default. Kotlin and the other tools use invokedynamic.
kt_kotlinc_options(name = "options", x_lambdas = "indy")

define_kt_toolchain(
    name = "kotlin",
    jvm_target = "21",
    kotlinc_options = ":options",
    experimental_use_abi_jars = True,
    experimental_treat_internal_as_private_in_abi_jars = True,
    experimental_remove_private_classes_in_abi_jars = True,
    experimental_remove_debug_info_in_abi_jars = True,
    experimental_reduce_classpath_mode = "KOTLINBUILDER_REDUCED",
)

kt_compiler_plugin(
    name = "serialization",
    id = "org.jetbrains.kotlin.serialization",
    compile_phase = True,
    stubs_phase = True,
    deps = ["@rules_kotlin//kotlin/compiler:kotlinx-serialization-compiler-plugin"],
)
'''


class Bazel(Tool):
    name = "bazel"

    def prepare(self, jars):
        """`jars` maps each library of the project to the locked files of its class path."""
        (self.root / ".bazelversion").write_text(BAZEL + "\n")
        (self.root / "MODULE.bazel").write_text(MODULE)
        (self.root / ".bazelignore").write_text(".bazel-base\n")
        imports = [f'kt_jvm_import(name = "{j.stem}", jar = "{j.relative_to(self.root)}")' for j in
                   sorted({j for files in jars.values() for j in files})]
        (self.root / "BUILD.bazel").write_text(ROOT + "\n".join([*imports, ""]))
        for m in self.project.modules:
            libraries = sorted({f"//:{j.stem}" for x in m.libraries for j in jars[x]})
            deps = [f"//{d}" for d in m.deps] + libraries
            sources = m.main.removeprefix(m.name + "/")
            text = ['load("@rules_kotlin//kotlin:jvm.bzl", "kt_jvm_library", "kt_jvm_test")', "kt_jvm_library(", f'    name = "{m.name}",',
                    f'    srcs = glob(["{sources}/**/*.kt"]),', f'    module_name = "{m.module_name}",', f"    deps = {deps!r},".replace("'", '"'),
                    '    visibility = ["//visibility:public"],']
            text += ['    plugins = ["//:serialization"],'] if m.serialization else []
            text.append(")")
            if m.tests:
                tests = [f":{m.name}", *deps, *(f"//:{j.stem}" for j in jars["junit:junit:4.13.2"])]
                text += ["kt_jvm_test(", '    name = "test",', '    srcs = glob(["src/test/kotlin/**/*.kt"]),',
                         f'    test_class = "{self.edits.test_class}",', f"    deps = {tests!r},".replace("'", '"'), ")"]
            (self.root / m.name / "BUILD.bazel").write_text("\n".join([*text, ""]))
        self.base = self.root / ".bazel-base"
        self.bazel = [self.env["BAZEL"], "--ignore_all_rc_files", f"--output_base={self.base}"]

    def command(self, job):
        verb, targets = ("test", [f"//{self.project.target(job)}:test"]) if job == "test" else ("build", self.targets(job))
        return [*self.bazel, verb, f"--jobs={self.threads}", f"--local_resources=cpu={self.threads}",
                "--java_language_version=21", "--java_runtime_version=local_jdk", "--tool_java_runtime_version=local_jdk",
                # Without a sandbox around what has no persistent worker, and with the cheaper of the class path settings.
                "--spawn_strategy=worker,local", "--@rules_kotlin//kotlin/settings:experimental_prune_transitive_deps=True",
                "--@rules_kotlin//kotlin/settings:experimental_strict_associate_dependencies=True",
                "--color=no", "--curses=no", *targets]

    def check(self, job, stdout):
        return [line for line in stdout.splitlines() if " process" in line]

    def classes(self, name, job):
        return self.root / "bazel-bin" / name / f"{name}.jar"

    def tests(self):
        return passed((self.root / "bazel-testlogs" / self.project.target("test") / "test").resolve())

    def stop(self):
        return [*self.bazel, "shutdown"]
