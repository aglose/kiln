"""Private Android readiness gate. Only use on a trusted HomeSafe checkout.

Run python3 engine/tests/homesafe.py SOURCE with the engine kiln in PATH,
JAVA_HOME, ANDROID_HOME and SDK Build Tools 36.0.0. Checks committed HEAD.
Optionally supply --services PATH for a local google-services.json. No release
credentials are needed. --import-only also permits --variant release.
Only the debug gate builds APKs. It checks structural parity, not runtime behavior.
"""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from zipfile import ZipFile

from duckduckgo_release import xml_without_lines
from kotlinconf_android import dex_classes


class Blocked(Exception):
    """Only fixed messages and counts may reach the CI log."""


def run(root, env, args, stage):
    result = subprocess.run(args, cwd=root, env=env, stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if result.returncode:
        raise Blocked(stage)
    return result.stdout


def checkout(source, dest, env, services):
    # A local clone excludes ignored credentials, uncommitted edits and outputs.
    run(source, env, ["git", "clone", "--quiet", "--local", "--shared", "--", str(source), str(dest)], "clone")
    if any((dest / name).exists() for name in ("kiln.lock", "kiln.xdl", ".kiln", "local.credentials.properties",
                                              "keystore.properties", "local.properties")):
        raise Blocked("expected a fresh Gradle checkout")
    if services:
        with (dest / "androidApp/google-services.json").open("xb") as out:
            out.write(services.read_bytes())


def kiln(root, env, stage, variant, *args):
    result = subprocess.run(["kiln", stage, *args, "--variant", variant, "--json"], cwd=root,
                            env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    try:
        report = json.loads(result.stdout)
    except ValueError:
        raise Blocked(f"{stage}: no valid JSON report") from None
    if result.returncode or report.get("ok") is not True or report.get("gaps") or report.get("order"):
        counts = Counter()
        for item in report.get("errors", []):
            message = item["message"]
            if message.startswith(("Kiln would build", "Say it in", "Kiln differs from")):
                continue
            for needle, label in (("devCompileOnly", "hot-reload"), ("Compose", "compose"),
                                  ("KMP", "multiplatform"), ("KSP", "processor"),
                                  ("plugin", "plugin"), ("class path", "classpath"),
                                  ("Gradle failed", "gradle")):
                if needle in message:
                    counts[label] += 1
                    break
            else:
                counts["other"] += 1
        raise Blocked(f"{stage}: gaps={len(report.get('gaps', []))} order={len(report.get('order', []))} "
                      f"errors={dict(counts)}")
    if stage in ("import", "check") and (report.get("variant") != variant or report.get("gaps") != []
                                        or report.get("order") != []):
        raise Blocked(f"{stage}: incomplete comparison")
    return report


def inventory(archive, activity):
    names = archive.namelist()
    if len(names) != len(set(names)) or "classes.dex" not in names:
        raise Blocked("duplicate APK entries or missing DEX")
    with archive.open("classes.dex") as stream:
        version = stream.read(8)[4:7]
    _, classes = dex_classes(archive, version=version, required=activity)
    entries = {n: archive.getinfo(n).compress_type for n in names
               if not re.fullmatch(r"classes[0-9]*\.dex|META-INF/[^/]+\.(?:SF|RSA|DSA|EC)", n)}
    return entries, classes


def compare(reference, candidate, env):
    tools = Path(env["ANDROID_HOME"]) / "build-tools/36.0.0"

    def inspect(apk):
        def tool(*args):
            return run(apk.parent, env, [tools / args[0], *args[1:]], args[0])
        tool("zipalign", "-c", "-P", "16", "4", apk)
        certs = tool("apksigner", "verify", "--print-certs", apk)
        signers = re.findall(rb"^Signer #\d+ certificate SHA-256 digest: ([a-f0-9]{64})$", certs, re.M)
        badging = tool("aapt2", "dump", "badging", apk)
        package = re.search(rb"^package: name='([\w.]+)\.debug'", badging)
        if not package or not signers:
            raise Blocked("missing debug identity")
        manifest = tool("aapt2", "dump", "xmltree", apk, "--file", "AndroidManifest.xml")
        manifest = re.sub(rb"^( *[NE]: .*) \(line=\d+\)$", rb"\1", manifest, flags=re.M)
        resources = tool("aapt2", "dump", "resources", apk)
        if b"E: manifest" not in manifest or b"resource 0x" not in resources:
            raise Blocked("incomplete APK inspection")
        return package[1], signers, manifest, resources

    identity = inspect(reference)
    if identity != inspect(candidate):
        raise Blocked("package, signer, manifest or resources differ")
    activity = b"L" + identity[0].replace(b".", b"/") + b"/MainActivity;"
    with ZipFile(reference) as left, ZipFile(candidate) as right:
        entries, classes = inventory(left, activity)
        if (entries, classes) != inventory(right, activity):
            raise Blocked("APK entry inventory, compression or DEX classes differ")
        for name in entries:
            if name in ("resources.arsc", "AndroidManifest.xml", "META-INF/MANIFEST.MF"):
                continue
            a, b = left.read(name), right.read(name)
            if a == b:
                continue
            if name.startswith("res/") and xml_without_lines(a) is not None and xml_without_lines(a) == xml_without_lines(b):
                continue
            raise Blocked("APK payload differs")


def gate(source, work, variant, services, import_only):
    env = {k: os.environ[k] for k in ("HOME", "PATH", "JAVA_HOME", "ANDROID_HOME", "LANG", "TMPDIR") if k in os.environ}
    env.update(KILN_STRICT_IMPORT="1", KILN_STORE=str(work / "store"), KILN_CACHE="off",
               GRADLE_USER_HOME=str(work / "gradle-home"), GRADLE_OPTS="-Dorg.gradle.daemon=false")
    project, reference = work / "project", work / "reference"
    checkout(source, project, env, services)
    if not import_only:
        shutil.copytree(project, reference, symlinks=True)
    kiln(project, env, "import", variant)
    kiln(project, env, "check", variant, "--offline", "--model", ".kiln/gradle.json")
    if import_only:
        return
    run(reference, env, ["./gradlew", "--no-scan", ":androidApp:assembleDebug"], "Gradle assembly")
    apks = list((reference / "androidApp/build/outputs/apk/debug").glob("*.apk"))
    if len(apks) != 1:
        raise Blocked("expected one Gradle debug APK")
    report = kiln(project, env, "build", variant, ":androidApp", "--once", "--locked")
    apk = (project / report["apk"]).resolve(strict=True)
    if not report["signed"] or not apk.is_relative_to(project.resolve()):
        raise Blocked("invalid Kiln APK output")
    compare(apks[0], apk, env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--services", type=Path)
    parser.add_argument("--variant", choices=("debug", "release"), default="debug")
    parser.add_argument("--import-only", action="store_true")
    args = parser.parse_args()
    if args.variant != "debug" and not args.import_only:
        parser.error("release requires --import-only")
    try:
        with tempfile.TemporaryDirectory() as tmp:
            gate(args.source.resolve(), Path(tmp).resolve(), args.variant, args.services, args.import_only)
    except Blocked as e:
        sys.exit(f"Blocked: {e}")
    except Exception as e:
        sys.exit(f"Readiness check failed ({type(e).__name__})")
    print("Strict import passed" if args.import_only else "Strict import and structural debug APK comparison passed")


if __name__ == "__main__":
    main()
