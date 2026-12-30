"""Qualify benchmarkRelease from a trusted local HomeSafe HEAD, without release keys.

Run python3 engine/tests/homesafe_benchmark.py SOURCE with tandoor in PATH,
JAVA_HOME, ANDROID_HOME and Android Build Tools 36.0.0. No simulator runs.
Only --startup-output NEW_DIRECTORY keeps the two qualified debug-signed APKs,
for HomeSafe's local headless scripts/ci/startup-perf.py gate (Gradle first).
Static checks do not establish startup performance or runtime equivalence.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
from zipfile import ZipFile

from homesafe import Blocked, checkout, run, tandoor
from homesafe_release import (_format_r8_class_diff, _locate_r8_reports, _parse_dex_bytes,
                              parse_proguard_map_details,
                              parse_r8_configuration, sanitized_env, validate_baseline_profile)

VARIANT = "benchmarkRelease"
KEY = "androidApp/debug-signing.ks"
KEY_SHA = "1c9d02e722d8a1deceb6064af5d1856e1eec3f8ffecfed1fd805a2e18eacae9b"
CERT_SHA = "331b24685b4c1f409e201e87e714d5804aee82abb55715f8f84f867e6ff9f8d3"
PACKAGE_SHA = "f9baa2111ab1fa6ff9e5df725b3b94ef7e6b5a52507b52880d476a29888ea96c"
FIXTURE_SHA = "ea0891a67505ae861ec0398ae700a22720f1a037969aa2f64230b15f545c7ce9"
FIELDS = {"test.serverUrl": "TEST_SERVER_URL", "test.username": "TEST_USERNAME", "test.password": "TEST_PASSWORD"}


def require(condition, message):
    if not condition:
        raise Blocked(message)


def environment(work, source):
    require(not any(k.startswith(("ANDROID_KEY", "ORG_GRADLE_PROJECT_", "TANDOOR_SIGNING_",
                                  "TANDOOR_PUBLISH_", "TANDOOR_REMOTE_CACHE_"))
                    or k in FIELDS.values() or k == "GRADLE_ENCRYPTION_KEY" for k in source),
            "inherited signing, Gradle or test overrides")
    env = sanitized_env(work, source)
    require(env.get("JAVA_HOME") and env.get("ANDROID_HOME"), "missing JDK or Android SDK")
    home = work / "home"
    home.mkdir()
    # Native launchers and Java use different mechanisms to find user settings.
    env.update(HOME=str(home), TMPDIR=str(work), JAVA_TOOL_OPTIONS=f"-Duser.home={home}",
               TANDOOR_THREADS="2", TANDOOR_HEAP="3g",
               GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0")
    return env


def regular(path):
    require(path.is_file() and path.resolve() == path, "missing or redirected file")
    return path


def prepare(root):
    keys = [p for p in root.rglob("*") if p.suffix.lower() in (".ks", ".keystore", ".jks", ".p12", ".pfx")]
    require(keys == [root / KEY] and hashlib.sha256(regular(keys[0]).read_bytes()).hexdigest() == KEY_SHA,
            "unexpected debug key or additional keystore")
    script = regular(root / "scripts/ci/startup-build.sh").read_text()
    # Consume only the reviewed fake Frigate fixture, never evaluate shell input.
    values = re.findall(r"^printf '([^']+)' > \"\$checkout/local.credentials.properties\"$", script, re.M)
    require(len(values) == 1, "unexpected startup fixture")
    raw = values[0].replace("\\n", "\n")
    require(hashlib.sha256(raw.encode()).hexdigest() == FIXTURE_SHA, "unrecognized startup fixture")
    props = dict(line.split("=", 1) for line in raw.splitlines())
    require(props.keys() == FIELDS.keys(), "unexpected startup fields")
    with (root / "local.credentials.properties").open("x") as out:
        out.write(raw)
    return {field: props[name] for name, field in FIELDS.items()}


def prepare_locked(root):
    """Use the checked-in benchmarkRelease model and the same fixture as Gradle."""
    constants = prepare(root)
    with (root / "local.properties").open("x") as out:
        out.writelines(f"{k}={v}\n" for k, v in constants.items())
    return constants


def local_fields(root, constants):
    # Pre-seeding local.properties makes Gradle's model reader mark even
    # release's literal empty fields as overridable. Inspect the generated
    # build types before allowing any values into the benchmark checkout.
    text = regular(root / "androidApp/tandoor.xdl").read_text()
    require('  debugKeystore "debug-signing.ks"' in text and "  buildTypes " in text,
            "missing generated benchmark signing configuration")
    # The sources block also has a benchmarkRelease entry.
    types = text.split("  buildTypes ", 1)[1].split("\n  sources ", 1)[0]

    def fields(name):
        blocks = re.findall(r"^( +)" + name + r": \{\n(.*?)^\1\}", types, re.M | re.S)
        require(len(blocks) == 1, "missing or ambiguous generated build type")
        values = re.findall(r"buildConfig \[([^]]+)\]", blocks[0][1])
        require(len(values) == 1, "missing build constants")
        return " ".join(values[0].split()).strip(", ")

    release, benchmark = fields("release"), fields(VARIANT)
    require(set(constants) == set(FIELDS.values()), "missing fake startup credentials")
    for name in constants:
        require(re.search(rf'(?:^|, ){name}: ""(?=,|$)', release),
                "release credentials must be literal empty strings")
        require(re.search(rf'(?:^|, ){name}: \{{ localProperty "{name}" \}}(?=,|$)', benchmark),
                "missing benchmark local property")
    return constants


def verify_model(root, model):
    apps = [m for m in model["modules"] if m["path"] == ":androidApp"]
    require(len(apps) == 1, "expected one Android application")
    app = apps[0]
    effective = app["effective"]
    types = [b for b in app["android"]["buildTypes"] if b["name"] == VARIANT]
    require(len(types) == 1 and app["variant"] == effective["buildType"] == VARIANT, "wrong build type")
    build = types[0]
    require(build["minify"] is build["shrink"] is effective["minify"] is True
            and build["debuggable"] is effective["testOnly"] is False
            and build["profileable"] is effective["profileable"] is True
            and "release" in build["fallbacks"], "expected optimized profileable release")
    sign = effective["signing"]
    require(build["signing"] == "debug" and sign["alias"].lower() == "androiddebugkey"
            and Path(sign["file"]) == root / KEY, "expected tracked debug signing")
    require(hashlib.sha256(effective["applicationId"].encode()).hexdigest() == PACKAGE_SHA,
            "unexpected application ID")
    profiles = root / "androidApp/src/release/generated/baselineProfiles"
    require(str(profiles) in effective["profileDirectories"], "missing release profile directory")
    for name in ("baseline-prof.txt", "startup-prof.txt"):
        require(regular(profiles / name).stat().st_size, "missing release profile rules")


def import_check(root, env, constants):
    require(not (root / "local.properties").exists(), "unexpected local properties before model extraction")
    try:
        tandoor(root, env, "import", VARIANT, "--android-only", "--once")
    except Blocked:
        # Missing local fields cannot pass the first comparison. Retry the
        # same extracted model only, without accepting gaps or changing XDL.
        if not (root / ".tandoor/import-pending").is_file() or not (root / "androidApp/tandoor.xdl").is_file():
            raise
        fields = local_fields(root, constants)
        regular(root / ".tandoor/gradle.json")
        with (root / "local.properties").open("x") as out:
            for name, value in fields.items():
                out.write(f"{name}={value}\n")
        tandoor(root, env, "import", VARIANT, "--android-only", "--once", "--model", ".tandoor/gradle.json")
    local_fields(root, constants)
    regular(root / "tandoor.xdl")
    model = regular(root / ".tandoor/gradle.json")
    lock = regular(root / "tandoor.lock").read_bytes()
    require(b"[import scope]\nandroid\n" in lock and b"[import]\nbenchmarkRelease\n" in lock
            and b"[gaps]" not in lock and not (root / ".tandoor/import-pending").exists(),
            "incomplete Android import")
    verify_model(root, json.loads(model.read_bytes()))
    tandoor(root, env, "check", VARIANT, "--android-only", "--offline", "--model", ".tandoor/gradle.json", "--once")
    require(regular(root / "tandoor.lock").read_bytes() == lock, "offline check changed lock")
    return lock


def manifest_identity(badging, manifest):
    package = re.findall(r"^package: name='([\w.]+)'", badging, re.M)
    require(len(package) == 1 and hashlib.sha256(package[0].encode()).hexdigest() == PACKAGE_SHA,
            "wrong APK package")
    # HomeSafe launches through activity aliases, which aapt2 badging can omit.
    require("android.intent.action.MAIN" in manifest and "android.intent.category.LAUNCHER" in manifest
            and "application-debuggable" not in badging, "missing launcher or debuggable APK")
    tree = re.sub(r"^( *[NE]: .*) \(line=\d+\)$", r"\1", manifest, flags=re.M)
    # Only inspect attributes of this element. Activity aliases also set
    # android:enabled and the order of the two profile flags is immaterial.
    profiles = re.findall(r"^ *E: profileable\n((?: +A: [^\n]+\n?)+)", tree, re.M)
    require(tree.count("E: application\n") == tree.count("E: profileable\n") == len(profiles) == 1
            and not re.search(r":(?:debuggable|testOnly)\([^)]*\)=(?!false$)", tree, re.M),
            "expected a shell-profileable, non-debug, non-test APK")
    for attr in ("shell(0x01010594)", "enabled(0x0101000e)"):
        key = "http://schemas.android.com/apk/res/android:" + attr
        require(re.findall(r"^ +A: " + re.escape(key) + r"=(.*)$", profiles[0], re.M) == ["true"],
                "expected enabled shell profiling")
    return tree


def payload(apk, constants):
    with ZipFile(apk) as archive:
        names = archive.namelist()
        require(len(names) == len(set(names)) and {"classes.dex", "resources.arsc", "AndroidManifest.xml"} <= set(names),
                "invalid APK inventory")
        dex = {}
        missing = {v.encode() + b"\0" for v in constants.values()}
        classes = set()
        for name in names:
            if re.fullmatch(r"classes[0-9]*\.dex", name):
                data = archive.read(name)
                info = _parse_dex_bytes(data, "benchmark")
                require(not classes.intersection(info["classes"]), "duplicate DEX class")
                classes.update(info["classes"])
                dex[name] = info
                missing = {value for value in missing if value not in data}
        require(not missing, "missing fake startup login in DEX")
        profile = archive.read("assets/dexopt/baseline.prof")
        metadata = archive.read("assets/dexopt/baseline.profm")
        require(profile.startswith(b"pro\x00010\0") and metadata.startswith(b"prm\x00002\0"),
                "unexpected baseline profile versions")
        validate_baseline_profile(profile, metadata, dex, "benchmark")
        return classes


def inspect(apk, reports, env, constants):
    tools = Path(env["ANDROID_HOME"]) / "build-tools/36.0.0"
    run(apk.parent, env, [tools / "zipalign", "-c", "-P", "16", "4", apk], "zipalign")
    cert = run(apk.parent, env, [tools / "apksigner", "verify", "--print-certs", apk], "signature")
    require(re.findall(rb"^Signer #\d+ certificate SHA-256 digest: (\S+)$", cert, re.M) == [CERT_SHA.encode()],
            "unexpected APK signer")
    badging = run(apk.parent, env, [tools / "aapt2", "dump", "badging", apk], "APK identity")
    tree = run(apk.parent, env, [tools / "aapt2", "dump", "xmltree", apk, "--file", "AndroidManifest.xml"], "manifest")
    identity = manifest_identity(badging.decode(), tree.decode())
    classes = payload(apk, constants)
    mapping, config, _ = _locate_r8_reports(reports, "benchmark")
    rules = parse_r8_configuration(regular(config), "benchmark")
    require(not any(rule.split()[0] in ("-dontshrink", "-dontobfuscate", "-dontoptimize") for rule in rules),
            "disabled R8 optimization")
    details = parse_proguard_map_details(regular(mapping).read_bytes(), "benchmark")
    require(any(orig != obf and obf in classes for orig, obf in details["orig_to_obf"].items()),
            "no R8 obfuscation in APK")
    # Synthetic and inlined class counts explain differences, never waive them.
    return identity, {"r8_" + key: details[key] for key in ("classes", "synth_classes", "inlined_classes")}


def compare(left, right):
    require(left[0] == right[0], "benchmark manifests differ")
    if left[1]["r8_classes"] != right[1]["r8_classes"]:
        raise Blocked(_format_r8_class_diff(left[1], right[1]))


def gate(source, work, output=None):
    env = environment(work, os.environ)
    project, reference = work / "project", work / "reference"
    sha = run(source, env, ["git", "rev-parse", "HEAD"], "revision").strip()
    require(re.fullmatch(rb"[a-f0-9]{40}", sha), "invalid revision")
    for root in (project, reference):
        checkout(source, root, env, None)
        require(run(root, env, ["git", "rev-parse", "HEAD"], "clone revision").strip() == sha,
                "checkout revision changed")
    constants = prepare(project)
    require(prepare(reference) == constants, "startup fixture mismatch")
    lock = import_check(project, env, constants)
    run(reference, env, ["./gradlew", "--no-daemon", "--no-build-cache", "--no-scan",
                         "-Dorg.gradle.jvmargs=-Xmx4096M -XX:+UseParallelGC -Dfile.encoding=UTF-8",
                         ":androidApp:assembleBenchmarkRelease"], "Gradle benchmark")
    outputs = reference / "androidApp/build/outputs"
    gradle = regular(outputs / "apk" / VARIANT / "androidApp-benchmarkRelease.apk")
    report = tandoor(project, env, "build", VARIANT, ":androidApp", "--once", "--locked")
    require(regular(project / "tandoor.lock").read_bytes() == lock, "build changed lock")
    folder = project / ".tandoor" / VARIANT / "androidApp"
    native = regular(project / report["apk"])
    require(report.get("signed") is True and native.parent == folder and native.suffix == ".apk",
            "unexpected native APK")
    left = inspect(gradle, outputs / "mapping" / VARIANT, env, constants)
    right = inspect(native, folder, env, constants)
    compare(left, right)
    if output is not None:
        destination = output.resolve()
        require(not output.is_symlink() and not destination.is_relative_to(source) and not destination.is_relative_to(work),
                "keep local startup APKs outside the checkout")
        destination.mkdir(mode=0o700)
        for apk, name in ((gradle, "gradle.apk"), (native, "tandoor.apk")):
            shutil.copyfile(apk, destination / name)
    return sha.decode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--startup-output", type=Path)
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            sha = gate(args.source.resolve(), Path(tmp).resolve(), args.startup_output)
    except Blocked as exc:
        sys.exit(f"Benchmark blocked: {exc}")
    except Exception as exc:
        sys.exit(f"Benchmark blocked ({type(exc).__name__})")
    print(f"Static benchmarkRelease checks passed for {sha}. Startup was not measured.")


if __name__ == "__main__":
    main()
