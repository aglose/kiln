#!/usr/bin/env python3
"""Compare warm KotlinConf :core builds on Apple silicon. See ../KOTLINCONF.md."""
import argparse
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import platform
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
import time
from zipfile import ZipFile

REVISION = "2e543d696f2916d1de652fd6df1772d370f7c65d"
EDIT = "core/src/commonMain/kotlin/org/jetbrains/kotlinconf/EventTimeZone.kt"
ORIGINAL = b"Europe/Berlin"
ZONES = [b"Europe/" + city for city in (
    b"Amsterdam", b"Andorra", b"Astrakhan", b"Athens", b"Belgrade", b"Bratislava",
    b"Brussels", b"Bucharest", b"Budapest", b"Chisinau", b"Copenhagen", b"Dublin",
)]
TARGETS = ["--target", "jvm", "--target", "android", "--target", "iosSimulatorArm64", "--klib"]
GRADLE = ["./gradlew", ":core:jvmJar", ":core:bundleAndroidMainAar",
          ":core:compileKotlinIosSimulatorArm64", "--configuration-cache", "--no-build-cache"]
ROOT_XDL = '''project {
  name "kotlinconf-core"
  tools { kotlin "2.5.0", androidPlugin "9.3.3" }
  repositories [:mavenCentral, :google]
}
'''
CORE_XDL = '''kmpLibrary {
  java 11
  jvm { java 21 }
  android { namespace "com.jetbrains.kotlinconf.core", androidResources false, compileSdk 37, compileSdkMinor 2, minSdk 28 }
  iosSimulatorArm64 { framework { baseName "KotlinConfCore", isStatic true } }
  iosArm64 {}
  serialization {}
  commonMain {
    api [
      "org.jetbrains.kotlinx:kotlinx-datetime:0.8.0",
      "org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0",
      "org.jetbrains.kotlinx:kotlinx-serialization-json:1.12.0",
    ]
  }
}
'''


def prepare(source, work):
    # Extract the exact commit, even if the user's checkout has local changes.
    gradle, tandoor = work / "gradle", work / "tandoor"
    gradle.mkdir()
    archive = work / "source.zip"
    subprocess.run(["git", "-C", source, "archive", "--format=zip", "-o", archive, REVISION], check=True)
    with ZipFile(archive) as z:
        z.extractall(gradle)
    (gradle / "gradlew").chmod(0o755)
    shutil.copytree(gradle / "core/src", tandoor / "core/src")
    (tandoor / "tandoor.xdl").write_text(ROOT_XDL)
    (tandoor / "core/tandoor.xdl").write_text(CORE_XDL)
    return {"gradle": gradle, "tandoor": tandoor}


def digest(files):
    checksums = [(name, hashlib.sha256(data).hexdigest()) for name, data in sorted(files.items())]
    return hashlib.sha256(json.dumps(checksums).encode()).hexdigest()


def contents(path):
    if path.is_dir():
        return {f.relative_to(path).as_posix(): f.read_bytes() for f in path.rglob("*") if f.is_file()}
    with ZipFile(path) as z:
        return {name: z.read(name) for name in z.namelist() if not name.endswith("/")}


def classes(jar, zone, version):
    with ZipFile(jar) as z:
        files = {name: z.read(name) for name in z.namelist() if name.endswith(".class")}
    edited = files["org/jetbrains/kotlinconf/EventTimeZoneKt.class"]
    if zone not in edited or (zone != ORIGINAL and ORIGINAL in edited):
        raise ValueError("Wrong time zone in EventTimeZoneKt.class")
    if len(files) != 78 or any(int.from_bytes(b[6:8], "big") != version for b in files.values()):
        raise ValueError(f"Expected 78 class files with major version {version}")
    return files


def inspect(root, zone):
    if root.name == "tandoor":
        base = root / ".tandoor"
        jar = base / "debug/core@jvm/core.jar"
        aar = base / "debug/core/core-debug.aar"
        klib = base / "iosSimulatorArm64/core/core.klib"
        if list(klib.parent.glob("*.framework")):
            raise ValueError("Tandoor linked a framework during the KLIB comparison")
    else:
        base = root / "core/build"
        jar = base / "libs/core-jvm.jar"
        aar = base / "outputs/aar/core.aar"
        klib = base / "classes/kotlin/iosSimulatorArm64/main/klib/core"
    jvm = classes(jar, zone, 65)
    with ZipFile(aar) as z:
        android = classes(BytesIO(z.read("classes.jar")), zone, 55)
    if jvm.keys() != android.keys():
        raise ValueError("Different class inventory on JVM and Android")
    native = contents(klib)
    manifest = native["default/manifest"].splitlines()
    if b"native_targets=ios_simulator_arm64" not in manifest or b"compiler_version=2.5.0" not in manifest:
        raise ValueError("Wrong native target or compiler")
    strings = native["default/ir/strings.knt"]
    if zone not in strings or (zone != ORIGINAL and ORIGINAL in strings):
        raise ValueError("Wrong time zone in native IR")
    inventory = digest({name: b"" for name in jvm})
    signatures = hashlib.sha256(native["default/indices/signatures.idx"]).hexdigest()
    return {"jvm": digest(jvm), "android": digest(android), "ios": digest(native),
            "class_inventory": inventory, "native_signatures": signatures}


def run(root, command, env):
    start = time.perf_counter_ns()
    proc = subprocess.run(command, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    elapsed = (time.perf_counter_ns() - start) / 1e9
    if proc.returncode:
        raise RuntimeError(f"{command} failed in {root}\n{proc.stdout[-3500:].decode(errors='replace')}")
    return elapsed


def measure(root, command, env, zones):
    source = root / EDIT
    original = source.read_bytes()
    if original.count(ORIGINAL) != 1:
        raise ValueError("Unexpected source revision")
    print(f"Warming {root.name}", flush=True)
    run(root, command, env)
    baseline = inspect(root, ORIGINAL)
    samples = []
    try:
        for index, zone in enumerate(zones, 1):
            for phase in ("unchanged", "edit", "undo"):
                expected = zone if phase == "edit" else ORIGINAL
                if phase != "unchanged":
                    source.write_bytes(original.replace(ORIGINAL, expected))
                load = os.getloadavg()[0]
                seconds = run(root, command, env)
                artifacts = inspect(root, expected)
                for key in ("jvm", "android", "ios"):
                    if (artifacts[key] != baseline[key]) != (phase == "edit"):
                        raise ValueError(f"{root.name} {phase} unexpected {key} payload in round {index}")
                samples.append(dict(round=index, phase=phase, zone=expected.decode(),
                                    seconds=seconds, load_1min=load, sha256=artifacts))
                print(f"{root.name} {index} {phase} {seconds:.3f}s", flush=True)
    finally:
        source.write_bytes(original)
    return {"samples": samples, "median_seconds": {
        phase: median(row["seconds"] for row in samples if row["phase"] == phase)
        for phase in ("unchanged", "edit", "undo")
    }}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="local clone of JetBrains/kotlinconf-app")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--gradle-first", action="store_true", help="reverse the engine order to check for run-order effects")
    parser.add_argument("--offline", action="store_true", help="also require offline setup and warm-up")
    parser.add_argument("--tandoor", type=Path, default=os.getenv("TANDOOR") or shutil.which("tandoor") or
                        Path(__file__).resolve().parents[1] / "target/release/tandoor")
    args = parser.parse_args()
    if not 1 <= args.rounds <= len(ZONES):
        parser.error(f"choose 1 to {len(ZONES)} rounds")
    env = dict(os.environ, TANDOOR_CACHE="off")
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        env.pop(key, None)
    if not env.get("JAVA_HOME"):
        parser.error("set JAVA_HOME to JDK 21")
    java = Path(env["JAVA_HOME"]) / "bin"
    env["PATH"] = f"{java}{os.pathsep}{env['PATH']}"
    sdk = Path(env.get("ANDROID_HOME", Path.home() / "Library/Android/sdk"))
    env["ANDROID_HOME"] = str(sdk)
    if not (sdk / "platforms/android-37.2/android.jar").is_file():
        parser.error("install Android SDK platform 37.2")
    version = subprocess.check_output([java / "java", "-version"], stderr=subprocess.STDOUT, text=True)
    if 'version "21' not in version:
        parser.error("set JAVA_HOME to JDK 21")
    tandoor = str(args.tandoor.resolve())
    result = dict(revision=REVISION, jdk=version.splitlines()[0], platform=platform.platform(),
                  cpu_count=os.cpu_count(), setup_offline=args.offline, gradle_version="9.9.1", kotlin_version="2.5.0",
                  tandoor_sha256=hashlib.sha256(Path(tandoor).read_bytes()).hexdigest(), rounds=args.rounds)
    with TemporaryDirectory() as tmp:
        roots = prepare(args.source.resolve(), Path(tmp).resolve())
        setup = ["--offline"] if args.offline else []
        run(roots["tandoor"], [tandoor, "lock", *setup], env)
        commands = {"tandoor": [tandoor, "build", ":core", *TARGETS, "--locked"], "gradle": GRADLE}
        result["order"] = list(reversed(commands)) if args.gradle_first else list(commands)
        for name in result["order"]:
            command = commands[name]
            root = roots[name]
            try:
                if not args.offline:
                    run(root, command, env)
                result[name] = measure(root, [*command, "--offline"], env, ZONES[:args.rounds])
                result[name]["command"] = [Path(command[0]).name, *command[1:], "--offline"]
            finally:
                if name == "tandoor":
                    run(root, [tandoor, "stop"], env)
        for left, right in zip(result["tandoor"]["samples"], result["gradle"]["samples"]):
            for key in ("class_inventory", "native_signatures"):
                if left["sha256"][key] != right["sha256"][key]:
                    raise ValueError(f"Different {key} in {left['phase']} round {left['round']}")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2) + "\n")
    for name in ("tandoor", "gradle"):
        print(name, result[name]["median_seconds"])


if __name__ == "__main__":
    main()
