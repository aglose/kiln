"""Private Android readiness gate. Only use on a trusted HomeSafe checkout.

Run python3 engine/tests/homesafe.py SOURCE with the engine tandoor in PATH,
JAVA_HOME, ANDROID_HOME and SDK Build Tools 36.0.0. Checks committed HEAD
using --android-only for Tandoor import and offline model verification.
Optionally supply --services PATH for a local google-services.json. No release
credentials are needed. --import-only also permits --variant release.
The debug gate compares APK structure and all host tests, excluding device behavior.
Use --lint to check the Android lint handoff as well.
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
from xml.etree import ElementTree
from zipfile import ZipFile

from duckduckgo_release import xml_without_lines
from kotlinconf_android import dex_classes

SYNTHETIC_DEX = re.compile(rb".+\$\$ExternalSynthetic[A-Za-z]+\d+;")


class Blocked(Exception):
    """Only fixed messages and counts may reach the CI log."""


def run(root, env, args, stage):
    try:
        result = subprocess.run(args, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except FileNotFoundError:
        raise Blocked(f"{stage}: executable not found") from None
    if result.returncode:
        raise Blocked(f"{stage} (exit={result.returncode})")
    return result.stdout


def checkout(source, dest, env, services):
    if not source.is_dir():
        raise Blocked("source checkout not found")
    # A local clone excludes ignored credentials, uncommitted edits and outputs.
    run(source, env, ["git", "clone", "--quiet", "--local", "--shared", "--", str(source), str(dest)], "clone")
    # HomeSafe carries an Android model alongside Gradle, imported for debug or
    # written by hand with no import record. Reimport independently
    # in this disposable clone, including for release, without inheriting its lock.
    lock = dest / "tandoor.lock"
    model = dest / "tandoor.xdl"
    if lock.is_file() and model.is_file() and not lock.is_symlink() and not model.is_symlink():
        data = lock.read_bytes()
        ours = b"\n[import]\ndebug\n" in data or b"\n[import]\n" not in data
        if ours and b"\n[import scope]\nandroid\n" in data:
            files = list(dest.rglob("tandoor.xdl"))
            if any(path.is_symlink() or not path.is_file() for path in files):
                raise Blocked("expected regular Android debug model files")
            for path in files:
                path.unlink()
            lock.unlink()
    if (any((dest / name).exists() or (dest / name).is_symlink() for name in ("tandoor.lock", "tandoor.xdl", ".tandoor", "local.credentials.properties",
                                                "keystore.properties", "local.properties"))
            or any(dest.rglob("tandoor.xdl"))):
        raise Blocked("expected a fresh Gradle checkout")
    if services is not None:
        if not services.is_file():
            raise Blocked("missing services file")
        target = dest / "androidApp/google-services.json"
        if not target.parent.is_dir():
            raise Blocked("missing androidApp directory")
        if target.exists():
            raise Blocked("services file already tracked in checkout")
        with target.open("xb") as out:
            out.write(services.read_bytes())


def classify_message(message):
    # sign.rs can include a private alias and a nested error in these messages.
    if any(fragment in message for fragment in (
        "only RSA keys are supported, and this one cannot be read as one (",
        "its certificate belongs to another key",
        "there is no certificate for it",
        "cannot read the certificate of the key",
        "there is no key with the alias ",
        "the protection of the key is not known",
        "the key is damaged",
        "the password of the key ",
        "cannot sign: ",
        "cannot sign the APK: ",
    )):
        return "signing"
    for needle, label in (
        ("unknown option", "cli"),
        ("outside the Android import", "android-scope"),
        ("no Android targets", "android-scope"),
        ("Android import needs", "android-scope"),
        ("check scope differs", "android-scope"),
        ("devCompileOnly", "hot-reload"),
        ("Compose", "compose"),
        ("Room", "room"),
        ("Metro", "metro"),
        ("KMP", "multiplatform"),
        ("KSP", "processor"),
        ("kapt", "processor"),
        ("processor", "processor"),
        ("Tandoor cannot verify Gradle's", "gradle-task"),
        ("source or generated directory", "sources"),
        ("source set", "sources"),
        ("signing", "signing"),
        ("keystore", "signing"),
        ("plugin", "plugin"),
        ("class path", "classpath"),
        ("tandoor.lock", "lock"),
        ("TANDOOR_STRICT_IMPORT", "strict-import"),
        ("Gradle failed", "gradle"),
        ("repository", "repository"),
        ("dependency", "dependency"),
        ("variant", "variant"),
    ):
        if needle in message:
            if label == "signing":
                return {
                    "JDK bundle signing failed (store)": "signing-store",
                    "JDK bundle signing failed (entry)": "signing-entry",
                    "JDK bundle signing failed (certificate)": "signing-certificate",
                    "JDK bundle signing failed (operation)": "signing-operation",
                }.get(message, label)
            return label
    return "other"


# build.rs names steps "<module or library> <operation>". Only the operation
# identifies the stage. Module names can contain words like "compose" or "sign".
STEP_LABELS = {
    "ksp": "ksp",
    "compose": "compose",
    "compose groups": "compose",
    "compose mapping": "compose",
    "manifest": "manifest",
    "aapt": "resources",
    "aapt2": "resources",
    "resource": "resources",
    "resources": "resources",
    "res": "resources",
    "link": "resources",
    "bundle resources": "resources",
    "small resources": "resources",
    "kotlin": "kotlin",
    "javac": "java",
    "java": "java",
    "java files": "java",
    "d8": "dex",
    "dex": "dex",
    "r dex": "dex",
    "one dex": "dex",
    "fixed dex": "dex",
    "library dex": "dex",
    "r8": "r8",
    "shrink": "r8",
    "profile rules": "r8",  # Input to shrink, distinct from the later profile step.
    "package": "package",
    "apk": "package",
    "bundle": "package",
    "sign": "sign",
    "signing": "sign",
}


def classify_step(step):
    lower = step.lower()
    operation = lower if lower in STEP_LABELS else lower.partition(" ")[2]
    return STEP_LABELS.get(operation, "other")


def tandoor(root, env, stage, variant, *args):
    try:
        result = subprocess.run(["tandoor", stage, *args, "--variant", variant, "--json"], cwd=root,
                                env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except FileNotFoundError:
        raise Blocked(f"{stage}: executable not found") from None
    try:
        report = json.loads(result.stdout)
    except ValueError:
        raise Blocked(f"{stage}: no valid JSON report (exit={result.returncode})") from None
    if not isinstance(report, dict):
        raise Blocked(f"{stage}: no valid JSON report (exit={result.returncode})")
    gaps = report.get("gaps")
    order = report.get("order")
    if result.returncode or report.get("ok") is not True or gaps or order:
        counts = Counter()
        failed_steps = Counter()
        for item in report.get("errors") or ():
            message = item.get("message", "") if isinstance(item, dict) else ""
            if message.startswith(("Tandoor would build", "Say it in", "Tandoor differs from",
                                   "Android-only import differs from")):
                continue
            counts[classify_message(message)] += 1
        # Build reports list failed steps. Host reports count failed tests and
        # list infrastructure failures separately under "broken".
        failures = report.get("broken" if stage == "test" else "failed")
        for item in failures if isinstance(failures, list) else ():
            if not isinstance(item, dict):
                failed_steps["other"] += 1
                continue
            failed_steps[classify_step(str(item.get("step", "")))] += 1
            for err in item.get("errors") or ():
                message = err.get("message", "") if isinstance(err, dict) else ""
                counts[classify_message(message)] += 1
        if not counts and isinstance(gaps, list):
            for gap in gaps:
                counts[classify_message(str(gap))] += 1
        gap_count = len(gaps) if isinstance(gaps, list) else 0
        order_count = len(order) if isinstance(order, list) else 0
        detail = f"{stage}: gaps={gap_count} order={order_count} errors={dict(counts)}"
        if failed_steps:
            detail += f" failed={dict(failed_steps)}"
        raise Blocked(detail)
    if stage in ("import", "check") and (report.get("variant") != variant or gaps != [] or order != []):
        raise Blocked(f"{stage}: incomplete comparison")
    return report


def normalize_resources(data):
    lines = data.splitlines()
    # Enum/flag symbols are emitted from a map. Keep IDs, values and duplicates,
    # and never reorder arrays, styles, configurations or other resource data.
    for i, line in enumerate(lines):
        if re.match(rb"^      \([^)]*\) \(attr\) ", line):
            end = i + 1
            while end < len(lines) and lines[end].startswith(b"        "):
                end += 1
            lines[i + 1:end] = sorted(lines[i + 1:end])
    return b"\n".join(lines)


def entry_bucket(name):
    if name.startswith("res/"):
        return "res"
    if name.startswith("assets/"):
        return "assets"
    if name.startswith("lib/"):
        return "lib"
    if name.startswith("META-INF/"):
        return "META-INF"
    return "other"


def inventory(archive, activity):
    names = archive.namelist()
    if len(names) != len(set(names)) or "classes.dex" not in names:
        raise Blocked("duplicate APK entries or missing DEX")
    with archive.open("classes.dex") as stream:
        header = stream.read(8)
    if len(header) != 8 or not header.startswith(b"dex\n") or header[7:8] != b"\0":
        raise Blocked("invalid DEX header")
    version = header[4:7]
    try:
        synthetic = set()
        _, classes = dex_classes(archive, version=version, required=activity, synthetic=synthetic)
    except ValueError as e:
        text = str(e)
        if text.startswith("Missing DEX class"):
            raise Blocked("missing launcher activity in DEX") from None
        if text.startswith("Duplicate DEX class"):
            raise Blocked("duplicate class in DEX") from None
        raise Blocked("invalid DEX inventory") from None
    entries = {n: archive.getinfo(n).compress_type for n in names
               if not re.fullmatch(r"classes[0-9]*\.dex|META-INF/[^/]+\.(?:SF|RSA|DSA|EC)", n)}
    return version, entries, classes - {c for c in synthetic if SYNTHETIC_DEX.fullmatch(c)}


def compare(reference, candidate, env):
    sdk = env.get("ANDROID_HOME") or env.get("ANDROID_SDK_ROOT")
    if not sdk:
        raise Blocked("ANDROID_HOME is not set")
    tools = Path(sdk) / "build-tools/36.0.0"

    def tool(apk, *args):
        return run(apk.parent, env, [tools / args[0], *args[1:]], args[0])

    def xml_tree(apk, name):
        tree = tool(apk, "aapt2", "dump", "xmltree", apk, "--file", name)
        if not re.search(rb"^ *E: ", tree, re.M):
            raise Blocked("incomplete APK inspection")
        return re.sub(rb"^( *[NE]: .*) \(line=\d+\)$", rb"\1", tree, flags=re.M)

    def inspect(apk):
        tool(apk, "zipalign", "-c", "-P", "16", "4", apk)
        certs = tool(apk, "apksigner", "verify", "--print-certs", apk)
        signers = re.findall(rb"^Signer #\d+ certificate SHA-256 digest: ([a-f0-9]{64})$", certs, re.M)
        badging = tool(apk, "aapt2", "dump", "badging", apk)
        package = re.search(rb"^package: name='([\w.]+)\.debug'", badging, re.M)
        if not package:
            raise Blocked("missing debug package identity")
        if not signers:
            raise Blocked("missing APK signer")
        launcher_match = re.search(rb"^launchable-activity: name='([\w.$]+)'", badging, re.M)
        launcher = launcher_match[1] if launcher_match else None
        if launcher and launcher.startswith(b"."):
            launcher = package[1] + b".debug" + launcher
        manifest = xml_tree(apk, "AndroidManifest.xml")
        resources = normalize_resources(tool(apk, "aapt2", "dump", "resources", apk))
        if b"E: manifest" not in manifest or b"resource 0x" not in resources:
            raise Blocked("incomplete APK inspection")
        return package[1], launcher, signers, manifest, resources

    ref_id = inspect(reference)
    cand_id = inspect(candidate)
    diffs = [label for label, a, b in zip(("package", "launcher", "signer", "manifest", "resources"), ref_id, cand_id)
             if a != b]
    if diffs:
        verb = "differs" if len(diffs) == 1 and diffs[0] != "resources" else "differ"
        raise Blocked(f"APK {', '.join(diffs)} {verb}")
    launcher = ref_id[1]
    activity = (b"L" + launcher.replace(b".", b"/") + b";"
                if launcher else b"L" + ref_id[0].replace(b".", b"/") + b"/MainActivity;")
    with ZipFile(reference) as left, ZipFile(candidate) as right:
        left_version, left_entries, left_classes = inventory(left, activity)
        right_version, right_entries, right_classes = inventory(right, activity)
        if left_version != right_version:
            raise Blocked("DEX version differs")
        only_left = left_entries.keys() - right_entries.keys()
        only_right = right_entries.keys() - left_entries.keys()
        if only_left or only_right:
            raise Blocked(
                f"APK entry inventory differs (only_gradle={dict(Counter(entry_bucket(n) for n in only_left))} "
                f"only_tandoor={dict(Counter(entry_bucket(n) for n in only_right))})"
            )
        comp_diffs = [n for n in left_entries if left_entries[n] != right_entries[n]]
        if comp_diffs:
            raise Blocked(
                f"APK entry compression differs ({dict(Counter(entry_bucket(n) for n in comp_diffs))})"
            )
        unexpected_left = left_classes - right_classes
        unexpected_right = right_classes - left_classes
        if unexpected_left or unexpected_right:
            raise Blocked(f"DEX classes differ (only_gradle={len(unexpected_left)} only_tandoor={len(unexpected_right)})")
        payload_diffs = Counter()
        for name in left_entries:
            if name in ("resources.arsc", "AndroidManifest.xml", "META-INF/MANIFEST.MF"):
                continue
            a, b = left.read(name), right.read(name)
            if a == b:
                continue
            if name.startswith("res/"):
                norm_a = xml_without_lines(a)
                if norm_a is not None and norm_a == xml_without_lines(b):
                    continue
                if a.startswith(b"\x03\x00\x08\x00") and b.startswith(b"\x03\x00\x08\x00"):
                    if xml_tree(reference, name) == xml_tree(candidate, name):
                        continue
            payload_diffs[entry_bucket(name)] += 1
        if payload_diffs:
            raise Blocked(f"APK payload differs ({dict(payload_diffs)})")


def host_cases(folder):
    """Retain repeated invocations, including parameterized tests with equal names."""
    cases = Counter()
    for path in folder.glob("TEST-*.xml"):
        try:
            suite = ElementTree.parse(path).getroot()
        except (OSError, ElementTree.ParseError):
            raise Blocked("host tests: unreadable JUnit report") from None
        tests = suite.findall("testcase")
        if (suite.tag != "testsuite" or suite.get("tests") != str(len(tests))
                or any(suite.get(k) != "0" for k in ("failures", "errors", "skipped"))):
            raise Blocked("host tests: incomplete, failed or skipped JUnit suite")
        for test in tests:
            cls, name = test.get("classname"), test.get("name")
            if not cls or not name or any(item.tag not in ("system-out", "system-err") for item in test):
                raise Blocked("host tests: missing identity or unsuccessful case")
            cases[cls, name] += 1
    return cases


def compare_hosts(reference, project, report):
    # HomeSafe maps features/<name> to :<name>, just like its top-level modules.
    expected = {}
    for folder in reference.glob("**/build/test-results/testAndroidHostTest"):
        module = ":" + folder.parents[2].name
        if module in expected or module == ":fake-frigate":
            raise Blocked("host tests: ambiguous Gradle module")
        expected[module] = host_cases(folder)
    if not any(expected.values()):
        raise Blocked("host tests: missing Android host results")
    expected[":fake-frigate"] = host_cases(reference / "fake-frigate/build/test-results/test")
    if not expected[":fake-frigate"]:
        raise Blocked("host tests: missing JVM server results")

    def check_counts(entry, count):
        if (entry.get("passed"), entry.get("failed"), entry.get("skipped")) != (count, 0, 0):
            raise Blocked("host tests: inconsistent Tandoor totals or failed/skipped tests")

    if report.get("failures") or report.get("broken") or not isinstance(report.get("modules"), list):
        raise Blocked("host tests: inconsistent Tandoor report")
    actual = {}
    paths = set()
    for entry in report["modules"]:
        module = entry["module"]
        folder = (project / entry["xml"]).resolve()
        if (module in actual or folder in paths or not folder.is_dir()
                or not folder.is_relative_to(project / ".tandoor/debug") or entry.get("same") is not False):
            raise Blocked("host tests: repeated, missing or stale Tandoor results")
        paths.add(folder)
        actual[module] = host_cases(folder)
        check_counts(entry, sum(actual[module].values()))
    count = sum(sum(cases.values()) for cases in actual.values())
    check_counts(report, count)
    missing = extra = 0
    for module in expected.keys() | actual.keys():
        left, right = expected.get(module, Counter()), actual.get(module, Counter())
        missing += sum((left - right).values())
        extra += sum((right - left).values())
    if missing or extra:
        raise Blocked(f"host tests differ (missing={missing}, extra={extra})")
    return count


def isolate_build_home(env, work):
    # JVMs can derive user.home from the OS account even when HOME is set.
    # Keep Gradle's App Check lookup and the native check in the same scratch
    # directory. Quote one JVM option without accepting caller-supplied flags.
    home = str(work.resolve() / "home")
    if '"' in home or not home.isprintable():
        raise Blocked("unsupported build home path")
    Path(home).mkdir(mode=0o700, parents=True, exist_ok=True)
    env.update(HOME=home, JAVA_TOOL_OPTIONS=f'"-Duser.home={home}"')


def gate(source, work, variant, services, import_only, lint=False):
    env = {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT", "LANG", "TMPDIR", "TANDOOR_CMDLINE_TOOLS")
           if k in os.environ}
    if "ANDROID_HOME" not in env and "ANDROID_SDK_ROOT" in env:
        env["ANDROID_HOME"] = env["ANDROID_SDK_ROOT"]
    if "JAVA_HOME" in env:
        java_bin = str(Path(env["JAVA_HOME"]) / "bin")
        path_entries = env.get("PATH", "").split(os.pathsep) if env.get("PATH") else []
        if path_entries[:1] != [java_bin]:
            env["PATH"] = os.pathsep.join([java_bin, *path_entries]) if path_entries else java_bin
    isolate_build_home(env, work)
    android_home = work / "android-home"
    android_home.mkdir(parents=True, exist_ok=True)
    env.update(TANDOOR_STRICT_IMPORT="1", TANDOOR_STORE=str(work / "store"), TANDOOR_CACHE="off",
               ANDROID_USER_HOME=str(android_home), GRADLE_USER_HOME=str(work / "gradle-home"),
               GRADLE_OPTS="-Dorg.gradle.daemon=false")
    project, reference = work / "project", work / "reference"
    checkout(source, project, env, services)
    if not import_only:
        shutil.copytree(project, reference, symlinks=True)
    tandoor(project, env, "import", variant, "--android-only")
    lock_file = project / "tandoor.lock"
    if (not (project / "tandoor.xdl").is_file() or not lock_file.is_file()
            or not (project / ".tandoor/gradle.json").is_file() or (project / ".tandoor/import-pending").exists()):
        raise Blocked("import: missing generated files or pending import marker")
    lock_bytes = lock_file.read_bytes()
    if b"[import scope]\nandroid\n" not in lock_bytes:
        raise Blocked("import: missing android-only scope in tandoor.lock")
    tandoor(project, env, "check", variant, "--android-only", "--offline", "--model", ".tandoor/gradle.json")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("check: tandoor.lock changed")
    if import_only:
        return
    gradle = ["./gradlew", "--no-daemon", "--no-scan", "--no-build-cache"]
    run(reference, env, [*gradle, ":androidApp:assembleDebug"], "Gradle assembly")
    apks = sorted((reference / "androidApp/build/outputs/apk/debug").glob("*.apk"))
    if len(apks) != 1:
        raise Blocked(f"expected one Gradle debug APK (found {len(apks)})")
    report = tandoor(project, env, "build", variant, ":androidApp", "--once", "--locked")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("build: tandoor.lock changed")
    apk_rel = report.get("apk")
    if report.get("signed") is not True or not isinstance(apk_rel, str):
        raise Blocked("invalid Tandoor APK output")
    try:
        apk = (project / apk_rel).resolve(strict=True)
    except OSError:
        raise Blocked("invalid Tandoor APK output") from None
    if not apk.is_file() or not apk.is_relative_to(project.resolve()):
        raise Blocked("invalid Tandoor APK output")
    compare(apks[0], apk, env)
    run(reference, env, [*gradle, ":fake-frigate:test", "testAndroidHostTest", "--continue"], "Gradle host tests")
    tests = tandoor(project, env, "test", variant, "--again", "--once", "--locked")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("test: tandoor.lock changed")
    count = compare_hosts(reference, project, tests)
    if lint:
        from homesafe_lint import check_lint
        check_lint(reference, project, env, run, tandoor, Blocked)
        if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
            raise Blocked("lint: tandoor.lock changed")
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--services", type=Path)
    parser.add_argument("--variant", choices=("debug", "release"), default="debug")
    parser.add_argument("--import-only", action="store_true")
    parser.add_argument("--lint", action="store_true")
    args = parser.parse_args()
    if args.lint and args.import_only:
        parser.error("--lint requires a full debug comparison")
    if args.variant != "debug" and not args.import_only:
        parser.error("release requires --import-only")
    services = args.services.resolve() if args.services else None
    try:
        with tempfile.TemporaryDirectory() as tmp:
            count = gate(args.source.resolve(), Path(tmp).resolve(), args.variant, services, args.import_only, args.lint)
    except Blocked as e:
        sys.exit(f"Blocked: {e}")
    except Exception as e:
        sys.exit(f"Readiness check failed ({type(e).__name__})")
    print("Strict Android-only import passed" if args.import_only
          else f"Strict Android-only import and structural debug APK comparison passed, {count} host tests matched")


if __name__ == "__main__":
    main()
