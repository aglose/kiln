#!/usr/bin/env python3
"""Compare warm KotlinConf :core JVM builds across four build systems."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory

from kotlinconf_core import EDIT, ORIGINAL, REVISION, ZONES, classes, digest, prepare, run
from kotlinconf_fourway.inputs import stage

TOOLS = ("tandoor", "gradle", "bazel", "buck2")
PHASES = ("unchanged", "edit", "undo")


def inspect(jar, zone, expected_names=None):
    files = classes(jar, zone, 65)
    names = sorted(files)
    if expected_names is not None and names != expected_names:
        raise ValueError(f"Different classes in {jar}: {set(names) ^ set(expected_names)}")
    if not any("$$serializer.class" in name for name in names):
        raise ValueError(f"Missing serialization plugin output in {jar}")
    return names, digest(files)


def api(jar, names, env):
    command = ["javap", "-public", "-s", "-classpath", str(jar)]
    output = subprocess.check_output(command + [n[:-6].replace("/", ".") for n in names], env=env)
    return hashlib.sha256(output).hexdigest()


def clean_command(command, root):
    # Avoid personal paths in published results.
    return [Path(command[0]).name, *(str(arg).replace(str(root), "$PROJECT") for arg in command[1:])]


def compare(args, work, env):
    from kotlinconf_fourway import bazel, buck
    roots = prepare(args.source.resolve(), work)
    # Kotlin encodes the module name in metadata and some generated method names.
    core = roots["tandoor"] / "core/tandoor.xdl"
    core.write_text(core.read_text().replace('  java 11', '  kotlin { moduleName "KotlinConfApp:core" }\n  java 11'))
    tandoor = str(args.tandoor.resolve())
    run(roots["tandoor"], [tandoor, "lock", "--offline"], env)
    commands = {
        "tandoor": [tandoor, "build", ":core", "--target", "jvm", "--locked", "--offline"],
        "gradle": ["./gradlew", ":core:jvmJar", "--offline", "--no-build-cache",
                   "--configuration-cache", "--max-workers=2"],
    }
    jars = {"gradle": roots["gradle"] / "core/build/libs/core-jvm.jar"}
    sources = {name: root / EDIT for name, root in roots.items()}
    original = sources["gradle"].read_bytes()
    if original.count(ORIGINAL) != 1 or sources["tandoor"].read_bytes() != original:
        raise ValueError("Unexpected pinned EventTimeZone.kt")
    src = roots["gradle"] / "core/src/commonMain/kotlin"
    if len(list(src.rglob("*.kt"))) != 4:
        raise ValueError("Expected the four KotlinConf core sources")
    baseline, samples = {}, []
    report = dict(revision=REVISION, jdk=subprocess.check_output(
        ["java", "-version"], stderr=subprocess.STDOUT, env=env, text=True).splitlines()[0],
        platform=platform.platform(), cpu_count=os.cpu_count(), kotlin="2.5.0", gradle="9.9.1",
        tandoor_sha256=hashlib.sha256(Path(tandoor).read_bytes()).hexdigest(),
        buck2=subprocess.check_output([env["BUCK2"], "--version"], env=env, text=True).strip(),
        rounds=args.rounds, samples=samples, baseline=baseline)
    with ExitStack() as stack:
        # Never stop the user's Gradle daemons. All other servers have private project roots.
        stack.callback(run, roots["tandoor"], [tandoor, "stop"], env)
        # Tandoor may need to populate its own store before the adapters copy the locked jars.
        setup = subprocess.check_output([*commands["tandoor"], "--json"], cwd=roots["tandoor"], env=env)
        jars["tandoor"] = roots["tandoor"] / json.loads(setup)["jar"]
        for name, adapter in [("bazel", bazel), ("buck2", buck)]:
            root = roots[name] = work / name
            shutil.copytree(src, root / "src")
            sources[name] = root / "src" / sources["gradle"].relative_to(src)
            manifest = stage(root, roots["tandoor"] / "tandoor.lock", args.store)
            if manifest != report.setdefault("inputs", manifest):
                raise ValueError("Different compiler or dependency inputs")
            commands[name], jars[name], stop = adapter.prepare(root, env)
            stack.callback(run, root, stop, env)
        report["bazel"] = (roots["bazel"] / ".bazelversion").read_text().strip()
        report["commands"] = {k: clean_command(v, roots[k]) for k, v in commands.items()}
        names = None
        for name in TOOLS:
            print(f"Checking {name}", flush=True)
            run(roots[name], commands[name], env)
            names, baseline[name] = inspect(jars[name], ORIGINAL, names)
            signature = api(jars[name], names, env)
            if signature != report.setdefault("public_api_sha256", signature):
                raise ValueError(f"Public JVM signatures differ for {name}")
        if len(set(baseline.values())) != 1:
            raise ValueError(f"Baseline class files differ between tools: {baseline}")
        report["class_count"] = len(names)
        report["class_names_sha256"] = digest({name: b"" for name in names})
        # Each tool leads once per four rounds. A new edit marker prevents replay of a prior edit.
        for index, zone in enumerate(ZONES[:args.rounds]):
            expected_digests = {}
            offset = index % len(TOOLS)
            for name in TOOLS[offset:] + TOOLS[:offset]:
                for phase in PHASES:
                    expected = zone if phase == "edit" else ORIGINAL
                    if phase != "unchanged":
                        sources[name].write_bytes(original.replace(ORIGINAL, expected))
                    load = os.getloadavg()[0]
                    seconds = run(roots[name], commands[name], env)
                    _, checksum = inspect(jars[name], expected, names)
                    if (checksum == baseline[name]) != (phase != "edit"):
                        raise ValueError(f"{name} {phase} returned an unexpected class payload")
                    if checksum != expected_digests.setdefault(phase, checksum):
                        raise ValueError(f"{name} class bytes differ in round {index + 1} {phase}")
                    samples.append(dict(tool=name, round=index + 1, phase=phase, seconds=seconds,
                                        zone=expected.decode(), load_1min=load, classes_sha256=checksum))
                    print(f"{name} {index + 1} {phase} {seconds:.3f}s", flush=True)
    report["median_seconds"] = {
        name: {phase: median(s["seconds"] for s in samples if s["phase"] == phase and s["tool"] == name)
               for phase in PHASES} for name in TOOLS}
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--rounds", type=int, choices=range(1, len(ZONES) + 1), default=4)
    parser.add_argument("--tandoor", type=Path, default=os.getenv("TANDOOR") or
                        Path(__file__).resolve().parents[1] / "target/release/tandoor")
    parser.add_argument("--store", type=Path, default=os.getenv("TANDOOR_STORE") or Path.home() / ".cache/tandoor")
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.store = args.store.resolve()
    env = dict(os.environ, TANDOOR_STORE=str(args.store), TANDOOR_CACHE="off", TANDOOR_THREADS="2")
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        env.pop(key, None)
    if not env.get("JAVA_HOME"):
        parser.error("set JAVA_HOME to JDK 21")
    env["PATH"] = str(Path(env["JAVA_HOME"]) / "bin") + os.pathsep + env["PATH"]
    if 'version "21' not in subprocess.check_output(
            ["java", "-version"], env=env, stderr=subprocess.STDOUT, text=True):
        parser.error("set JAVA_HOME to JDK 21")
    for key, executable in [("BAZEL", "bazelisk"), ("BUCK2", "buck2")]:
        installed = shutil.which(env.get(key) or executable, path=env["PATH"])
        if not installed:
            parser.error(f"install {executable} or set {key}")
        env[key] = installed
    with TemporaryDirectory(prefix="kotlinconf-jvm-") as temp:
        report = compare(args, Path(temp).resolve(), env)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    print(report["median_seconds"])


if __name__ == "__main__":
    main()
