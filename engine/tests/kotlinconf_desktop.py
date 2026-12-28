#!/usr/bin/env python3
"""Build the pinned KotlinConf desktop JAR and compare a prebuilt Gradle JAR.

Use JDK 21 and a clone with :app:desktopApp:jar built at the pinned revision.
This check compares the desktop module and its packaged title resource. It
neither starts Gradle nor opens an application window. It excludes the native
desktop installer, release shrinking and runtime behavior.
"""
import argparse
from base64 import b64encode
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from kotlinconf_core import REVISION, contents, run
from kotlinconf_shared import prepare as prepare_shared
from kotlinconf_ui import compare_files, sha

MODULE = Path("app/desktopApp")
STRINGS = MODULE / "src/main/composeResources/values/strings.xml"
VALUES = "composeResources/org.jetbrains.kotlinconf.generated.resources.desktop/values/strings.main.cvr"
GENERATED = "org/jetbrains/kotlinconf/generated/resources/desktop/"
DESKTOP_XDL = '''jvmLibrary {
  java 21
  kotlin { moduleName "KotlinConfApp.app:desktopApp" }
  compose {}
  composeResources { packageOfResClass "org.jetbrains.kotlinconf.generated.resources.desktop" }
  metro { version "1.6.1" }
  dependencies {
    implementation [
      :projects.app.shared, :libs.compose.foundation,
      :libs.compose.components.resources, :libs.kotlinx.coroutines.swing,
    ]
  }
}
'''


def add_desktop(gradle, tandoor):
    shutil.copytree(gradle / MODULE / "src", tandoor / MODULE / "src")
    (tandoor / MODULE / "tandoor.xdl").write_text(DESKTOP_XDL)


def prepare(source, tmp):
    gradle, tandoor = prepare_shared(source, tmp, android=False)
    add_desktop(gradle, tandoor)
    return tandoor


def inspect(jar, env):
    files = contents(jar)
    classes = sorted(name for name in files if name.endswith(".class"))
    if len(classes) != 11 or any(int.from_bytes(files[n][6:8], "big") != 65 for n in classes):
        raise ValueError(f"{jar} expected 11 class files targeting Java 21")
    names = [name[:-6].replace("/", ".") for name in classes]
    api = subprocess.check_output(["javap", "-public", "-s", "-classpath", jar, *names], env=env)
    if b"public static void main(java.lang.String[]);" not in api or VALUES not in files:
        raise ValueError(f"{jar} lacks the desktop entry point or string resources")
    return files, api


def check(tandoor, reference, binary, env, offline):
    original, api = inspect(reference, env)
    source = tandoor / STRINGS
    before = source.read_bytes()
    if before.count(b">KotlinConf<") != 1:
        raise ValueError("Unexpected desktop string resource")
    command = [binary, "build", ":app:desktopApp", "--locked", "--json"]

    def build(setup=False):
        args = command if setup and not offline else [*command, "--offline"]
        proc = subprocess.run(args, cwd=tandoor, env=env, stdout=subprocess.PIPE, text=True)
        if proc.returncode:
            raise RuntimeError(f"Desktop build failed\n{proc.stdout[-3000:]}")
        result = json.loads(proc.stdout)
        return Path(result["jar"]), result["steps"]

    setup = ["--offline"] if offline else []
    run(tandoor, [binary, "lock", *setup], env)
    try:
        jar, _ = build(setup=True)
        baseline = sha(jar.read_bytes())
        files, tandoor_api = inspect(jar, env)
        if original.keys() != files.keys() or api != tandoor_api:
            raise ValueError("Desktop JAR entry names or public signatures differ from Gradle")
        # The generated Kotlin sources have different line numbers. Check
        # their public API above and require identical bytes everywhere else.
        def comparable(entries):
            return {n: b for n, b in entries.items() if not n.startswith(GENERATED)}

        compare_files("Desktop application classes and resources", comparable(original), comparable(files))
        if build()[1] or sha(jar.read_bytes()) != baseline:
            raise ValueError("Desktop JAR was not reused offline")
        print("Desktop JAR inventory, public API, app classes, metadata, resources and offline reuse passed")

        source.write_bytes(before.replace(b">KotlinConf<", b">Desktop check<"))
        jar, steps = build()
        edited = sha(jar.read_bytes())
        changed = contents(jar)
        if b64encode(b"Desktop check") not in changed[VALUES] or changed[VALUES] == original[VALUES]:
            raise ValueError("Edited app title missing from the desktop JAR")
        run(tandoor, [binary, "stop"], env)
        shutil.rmtree(tandoor / ".tandoor")
        if sha(build()[0].read_bytes()) != edited:
            raise ValueError("Incremental desktop JAR differs from clean offline build")
        source.write_bytes(before)
        if sha(build()[0].read_bytes()) != baseline:
            raise ValueError("Desktop title undo did not reproduce the baseline JAR")
        print("Desktop title edit, clean rebuild and undo passed")
        return {"revision": REVISION, "gradle_jar_sha256": sha(reference.read_bytes()),
                "tandoor_jar_sha256": baseline, "edited_jar_sha256": edited, "public_api_sha256": sha(api),
                "edit_steps": [step["step"] for step in steps],
                "different_generated_classes": sorted(n for n in original if original[n] != files[n])}
    finally:
        source.write_bytes(before)
        run(tandoor, [binary, "stop"], env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="clone of JetBrains/kotlinconf-app at the pinned revision")
    parser.add_argument("--reference", type=Path, help="prebuilt :app:desktopApp:jar output from that revision")
    parser.add_argument("--tandoor", type=Path, default=os.getenv("TANDOOR") or
                        Path(__file__).resolve().parents[1] / "target/release/tandoor")
    parser.add_argument("--offline", action="store_true", help="also require offline lock and first build")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    source = args.source.resolve()
    reference = args.reference or source / MODULE / "build/libs/desktopApp.jar"
    if not args.reference and subprocess.check_output(
            ["git", "-C", source, "rev-parse", "HEAD"], text=True).strip() != REVISION:
        parser.error(f"expected {REVISION} or an explicit --reference JAR from that revision")
    if not reference.is_file():
        parser.error(f"missing prebuilt Gradle JAR {reference}")
    env = dict(os.environ, TANDOOR_CACHE="off")
    env.setdefault("TANDOOR_THREADS", "2")
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        env.pop(key, None)
    if not env.get("JAVA_HOME"):
        parser.error("set JAVA_HOME to JDK 21")
    env["PATH"] = os.pathsep.join([str(Path(env["JAVA_HOME"]) / "bin"), env["PATH"]])
    with TemporaryDirectory(prefix="tandoor-kotlinconf-desktop-") as work:
        tandoor = prepare(source, Path(work).resolve())
        result = check(tandoor, reference.resolve(), str(args.tandoor.resolve()), env, args.offline)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
