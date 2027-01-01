"""Tandoor's adapter: build files, commands and where the results are."""
import json
from pathlib import Path
import shutil

from fixture import ANDROID_GRADLE, BUILD_TOOLS, COMPILE_SDK, HERE, KOTLIN, LIBRARIES, MIN_SDK, MODULES, TEST_CLASS, TEST_MODULE, write


def library(name):
    return ":libs." + name.replace("-", ".")


def build_files(root):
    rows = "\n".join(f'{name} = "{coordinate}"' for name, coordinate in LIBRARIES.items())
    write(root / "gradle/libs.versions.toml", f'[versions]\nkotlin = "{KOTLIN}"\n\n[libraries]\n{rows}\n')
    write(root / "tandoor.xdl", f'''project {{
  name "race"
  defaultVariant "debug"
  tools {{ kotlin :libs.versions.kotlin, androidBuildTools "{BUILD_TOOLS}", androidBuilder "{ANDROID_GRADLE}" }}
  defaults [
    Module {{ java 11 }},
    Android {{
      compileSdk {COMPILE_SDK}
      minSdk {MIN_SDK}
    }},
  ]
}}
''')
    for name, module in MODULES.items():
        kind = {"jvm": "jvmLibrary", "app": "androidApplication"}.get(module["kind"], "androidLibrary")
        lines = [] if kind == "jvmLibrary" else [f'namespace "{module["namespace"]}"']
        if kind == "androidApplication":
            lines += ['applicationId "race.app"', "versionCode 1", 'versionName "1"', f"targetSdk {COMPILE_SDK}"]
        if module["kind"] in ("app", "compose"):
            lines.append("compose {}")
        deps = [f":projects.{d}" for d in module["deps"]] + [library(n) for n in module["libraries"]]
        lines.append(f"dependencies {{ implementation [{', '.join(deps)}] }}")
        if module["tests"]:
            lines.append(f"testDependencies {{ unit {{ implementation [{', '.join(map(library, module['tests']))}] }} }}")
        write(root / name / "tandoor.xdl", kind + " {\n" + "".join(f"  {line}\n" for line in lines) + "}\n")


class Tandoor:
    name = "tandoor"

    def __init__(self, root, env):
        self.root, self.tool, self.offline = root, env["TANDOOR"], False

    def command(self, job):
        # An empty machine gets its libraries in the first builds, which race.py does not time.
        flags = ["--locked", *(["--offline"] if self.offline else []), "--json"]
        if job == "test":
            return [self.tool, "test", f":{TEST_MODULE}", "--only", TEST_CLASS, *flags]
        return [self.tool, "build", ":app", *flags]

    def apk(self):
        return self.root / ".tandoor/debug/app/app-debug.apk"

    def test_xml(self):
        return self.root / f".tandoor/debug/{TEST_MODULE}@test/results"

    def clean(self):
        shutil.rmtree(self.root / ".tandoor")

    def stop(self):
        return [self.tool, "stop"]

    def steps(self, stdout):
        """The steps that ran and their seconds, for a first look at a loss."""
        return [(s["step"], s["seconds"]) for s in json.loads(stdout).get("steps", [])]


def prepare(root, env):
    build_files(root)
    shutil.copyfile(HERE / "tandoor.lock", root / "tandoor.lock")
    return Tandoor(root, env)
