"""Tandoor and Gradle projects for the generated sources of the race."""
import json
import re
import shutil
import subprocess
from xml.etree import ElementTree

from kotlinconf_core import CORE_XDL, ROOT_XDL
from .fixture import CLEAN, JUNIT, KOTLIN


def passed(folder):
    """The names of the tests in JUnit's XML, all of which must have passed."""
    names = []
    for file in folder.rglob("*.xml"):
        for case in ElementTree.parse(file).iter("testcase"):
            if any(case.find(tag) is not None for tag in ("failure", "error", "skipped")):
                raise ValueError(f"{case.get('name')} did not pass")
            names.append(case.get("name"))
    return names


class Tool:
    """One build system with a project and a server of its own."""
    def __init__(self, project, edits, root, env, threads):
        self.project, self.edits, self.root, self.env, self.threads = project, edits, root, env, threads
        # Setup, outside of the timer, may need the network. Every timed command is offline.
        self.offline = ["--offline"] if env.get("RACE_OFFLINE") else []

    def targets(self, job):
        """What Bazel and Buck2 have to be asked for. For one library they make only the interfaces of the modules
        below it. Gradle and Tandoor always make their classes too, which a program needs to run."""
        return [f"//{name}:{name}" for name in self.project.closure(self.project.target(job))]

    def downloads(self):
        """Commands that fetch what the offline commands of the race need, for the first project of the tool."""
        return []

    def tests(self):
        """Names of the tests that the last test command reported as passed."""
        raise NotImplementedError


class Tandoor(Tool):
    name = "tandoor"

    def prepare(self, lock=None):
        """Write the build files. Without the lock of an equal project, make one, which also builds the project."""
        self.tool = self.env["TANDOOR"]
        if self.project.name == "core":
            (self.root / "tandoor.xdl").write_text(ROOT_XDL)
            core = CORE_XDL.replace("  java 11", '  kotlin { moduleName "KotlinConfApp:core" }\n  java 11')
            (self.root / "core/tandoor.xdl").write_text(core)
        else:
            (self.root / "tandoor.xdl").write_text(
                f'project {{\n  name "modules"\n  tools {{ kotlin "{KOTLIN}" }}\n  repositories [:mavenCentral]\n}}\n')
        for m in self.project.modules:
            if m.common:
                continue
            libraries = [f":projects.{d}" for d in m.deps] + [f'"{x}"' for x in m.libraries]
            text = ["jvmLibrary {", "  java 21", f'  kotlin {{ moduleName "{m.module_name}" }}']
            text += ["  kotlinSerialization {}"] if m.serialization else []
            text += [f"  dependencies {{ implementation [{', '.join(libraries)}] }}"]
            text += [f'  testDependencies {{ unit {{ implementation ["{JUNIT}"] }} }}'] if m.tests else []
            (self.root / m.name / "tandoor.xdl").write_text("\n".join([*text, "}", ""]))
        if lock:
            shutil.copy(lock, self.root / "tandoor.lock")
            return
        # Only a test run without --locked adds the libraries of the tests to the lock.
        for command in (["lock"], ["test", f":{self.project.target('test')}"]):
            subprocess.run([self.tool, *command, *self.offline], cwd=self.root, env=self.env, check=True)

    def command(self, job):
        name = self.project.target(job)
        if job == "test":
            return [self.tool, "test", f":{name}", "--only", "RevisionTest", "--locked", "--offline", "--json"]
        target = ["--target", "jvm"] if self.project[name].common else []
        return [self.tool, "build", f":{name}", *target, "--locked", "--offline", "--json"]

    def check(self, job, stdout):
        self.last = json.loads(stdout)
        if not self.last["ok"]:
            raise ValueError("Tandoor reported a failed build")
        steps = [s["step"] for s in self.last.get("steps", [])]
        if job in CLEAN and sum(s.endswith(" kotlin") for s in steps) != len(self.project.closure(self.project.target(job))):
            raise ValueError(f"this was not a clean build: {steps}")
        return steps

    def classes(self, name, job):
        # With an Android target in the project, `tandoor test` compiles the variant "debug" and `tandoor build` "main".
        variant = "debug" if self.project.name == "core" and job == "test" else "main"
        folder = self.root / ".tandoor" / variant / (name + "@jvm" if self.project[name].common else name)
        if name == self.project.target(job) and job != "test":
            return folder / f"{name}.jar"
        return folder / "kotlin"

    def tests(self):
        return passed(self.root / self.last["modules"][0]["xml"])

    def stop(self):
        return [self.tool, "stop"]


class Gradle(Tool):
    name = "gradle"

    def prepare(self, kotlinconf):
        """`kotlinconf` has the Gradle wrapper, and for :core the project's own build files."""
        libraries = lambda m: [f'implementation(project(":{d}"))' for d in m.deps] + [f'implementation("{x}")' for x in m.libraries]
        for name in ("gradlew", "gradle/wrapper"):
            copy = shutil.copytree if (kotlinconf / name).is_dir() else shutil.copy
            (self.root / name).parent.mkdir(exist_ok=True)
            copy(kotlinconf / name, self.root / name)
        settings = self.root / "settings.gradle.kts"
        if self.project.name == "core":
            shutil.copytree(kotlinconf, self.root, dirs_exist_ok=True, ignore=shutil.ignore_patterns(".git", "src"))
            settings.write_text(settings.read_text() + 'include(":consumer")\ninclude(":prime")\n')
        else:
            settings.write_text("""pluginManagement { repositories { gradlePluginPortal(); mavenCentral() } }
dependencyResolutionManagement { repositories { mavenCentral() } }
rootProject.name = "modules"
""" + "".join(f'include(":{m.name}")\n' for m in self.project.modules))
            (self.root / "build.gradle.kts").write_text("plugins {\n" + "".join(
                f'    id("org.jetbrains.kotlin.{x}") version "{KOTLIN}" apply false\n' for x in ("jvm", "plugin.serialization")) + "}\n")
            (self.root / "gradle.properties").write_text(
                "org.gradle.jvmargs=-Xmx4096M -Dfile.encoding=UTF-8\nkotlin.daemon.jvmargs=-Xmx4G\norg.gradle.parallel=true\n")
        for m in self.project.modules:
            if m.common:
                continue
            text = ["plugins {", '    id("org.jetbrains.kotlin.jvm")']
            text += ['    id("org.jetbrains.kotlin.plugin.serialization")'] if m.serialization else []
            text += ["}", "kotlin {", "    jvmToolchain(21)", f'    compilerOptions.moduleName.set("{m.module_name}")', "}", "dependencies {"]
            text += [f"    {x}" for x in libraries(m)]
            text += [f'    testImplementation("{JUNIT}")'] if m.tests else []
            (self.root / m.name / "build.gradle.kts").write_text("\n".join([*text, "}", ""]))

    def command(self, job):
        name = self.project.target(job)
        task = "jvmJar" if self.project[name].common else "jar"
        target = [f":{name}:test", "--tests", "*RevisionTest"] if job == "test" else [f":{name}:{task}"]
        # On macOS the events of --watch-fs can come more than a second after an edit, and Gradle then calls a stale
        # output up to date. Looking at the files itself it is never wrong, and not slower in projects of this size.
        return ["./gradlew", *target, "--offline", "--no-watch-fs", "--no-build-cache", "--configuration-cache", "--parallel",
                "--no-scan", "--console=plain", f"--max-workers={self.threads}"]

    def downloads(self):
        return [] if self.offline else [[x for x in self.command(job) if x != "--offline"] for job in ("prime", "clean-warm", "test")]

    def check(self, job, stdout):
        if job not in ("prime", *CLEAN) and "Configuration cache entry reused" not in stdout and "Reusing configuration cache" not in stdout:
            raise ValueError("Gradle did not reuse its configuration")
        return re.findall(r"^> Task (:\S+)$", stdout, re.M)

    def classes(self, name, job):
        common = self.project[name].common
        if name == self.project.target(job) and job != "test":
            return self.root / name / "build/libs" / ("core-jvm.jar" if common else f"{name}.jar")
        kind = "jvm/main" if common else "main"
        return self.root / name / "build/classes/kotlin" / kind

    def tests(self):
        return passed(self.root / self.project.target("test") / "build/test-results/test")

    def stop(self):
        return ["./gradlew", "--stop"]
