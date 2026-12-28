"""Compare an unsigned DuckDuckGo release with the pinned Gradle build."""
import argparse
from collections import Counter
from difflib import unified_diff
import hashlib
from itertools import islice
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from duckduckgo_build import checkout, tandoor, prepare

# 5.308.0 release merge. Keep debug measurements on the original baseline.
RELEASE_REVISION = "ac02b6ba945cd6f6c316b70dd765725767cfd960"


def identity(apk):
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
    subprocess.run([tools / "zipalign", "-c", "-P", "16", "4", apk], check=True)
    result = subprocess.run([tools / "apksigner", "verify", apk], text=True, capture_output=True)
    if result.returncode != 1 or "Missing META-INF/MANIFEST.MF" not in result.stderr:
        raise AssertionError(f"Expected an unsigned release. {result.stderr[:400]}")
    report = subprocess.check_output([tools / "aapt2", "dump", "badging", apk], text=True)
    package = re.search(r"package: name='([^']+)' versionCode='([^']+)' versionName='([^']+)'", report)
    assert package and package[1] == "com.duckduckgo.mobile.android", report[:240]
    minimum = re.search(r"^(?:minSdkVersion|sdkVersion):'(\d+)'", report, re.M)
    target = re.search(r"^targetSdkVersion:'(\d+)'", report, re.M)
    assert minimum and target, report[:400]
    return package.groups(), minimum[1], target[1]


def dump(apk, kind, *args):
    aapt = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0/aapt2"
    return subprocess.check_output([aapt, "dump", kind, apk, *args]).decode("utf-8")


def xml_tree(apk, name):
    tree = dump(apk, "xmltree", "--file", name)
    assert re.search(r"^ *E: ", tree, re.M), f"No decoded elements in {name}"
    # Only the source positions on namespace/element records. The same
    # sequence in a text node or attribute is part of the value.
    return re.sub(r"^( *[NE]: .*) \(line=\d+\)$", r"\1", tree, flags=re.M)


def xml_without_lines(data):
    # Avoid thousands of SDK process launches when only ResXMLTree_node
    # lineNumber changed. Leave the string pool, IDs, comments, attributes
    # and values intact. Fall back to aapt2 on any unfamiliar layout.
    if len(data) < 8 or struct.unpack_from("<HHI", data) != (3, 8, len(data)):
        return None
    result = bytearray(data)
    offset = 8
    while offset < len(data):
        if offset + 8 > len(data):
            return None
        kind, header, size = struct.unpack_from("<HHI", data, offset)
        if not 8 <= header <= size <= len(data) - offset:
            return None
        if 0x100 <= kind <= 0x104:
            if header != 16:
                return None
            struct.pack_into("<I", result, offset + 8, 0)
        offset += size
    return result


def resource_table(apk):
    lines = dump(apk, "resources").split("\n")
    # Enum/flag symbols are a map. Keep IDs, values and duplicates, and
    # never reorder arrays, styles, configurations or other resource data.
    for i, line in enumerate(lines):
        if re.match(r"^      \([^)]*\) \(attr\) ", line):
            end = i + 1
            while end < len(lines) and lines[end].startswith("        "):
                end += 1
            lines[i + 1:end] = sorted(lines[i + 1:end])
    assert any(line.startswith("    resource 0x") for line in lines), "Empty resource dump"
    return "\n".join(lines)


def compare_resources(reference, apk):
    errors = []

    def check(name, left, right):
        if left != right:
            diff = unified_diff(left.split("\n"), right.split("\n"), "Gradle", "Tandoor", lineterm="")
            errors.append(name + "\n" + "\n".join(islice(diff, 18)))

    check("resources.arsc", resource_table(reference), resource_table(apk))
    with ZipFile(reference) as gradle, ZipFile(apk) as tandoor:
        count = 0
        for name in sorted(gradle.namelist()):
            if name != "AndroidManifest.xml" and not name.startswith("res/"):
                continue
            left, right = gradle.read(name), tandoor.read(name)
            # AAPT2 shortens paths. Identify compiled XML by its chunk
            # header, including files with no extension. Raw XML stays raw.
            if name == "AndroidManifest.xml" or left.startswith(b"\x03\x00\x08\x00") or right.startswith(b"\x03\x00\x08\x00"):
                count += 1
                if name != "AndroidManifest.xml":
                    if left == right:
                        continue
                    normalized = xml_without_lines(left)
                    if normalized is not None and normalized == xml_without_lines(right):
                        continue
                check(name, xml_tree(reference, name), xml_tree(apk, name))
            elif name.endswith(".xml") and left != right:
                errors.append(f"Raw XML differs: {name}")
    print(f"Checked resource table and {count} binary XML files; {len(errors)} differences")
    assert not errors, "\n".join(errors[:10])


def sidecars(reference, apk):
    # AGP's numbered directories aren't API levels. Resolve them from
    # output-metadata.json, which travels with the saved reference APK.
    directory = reference.parent
    metadata = json.loads((directory / "output-metadata.json").read_text())
    gradle = {}
    for item in metadata.get("baselineProfiles", []):
        api = item["minApi"]
        assert api in (28, 31) and api not in gradle, item
        name, = item["baselineProfiles"]
        gradle[api] = directory / name
    assert set(gradle.values()) == set(directory.rglob("*.dm")), "Gradle .dm inventory differs from output metadata"
    tandoor = {api: apk.parent / "profile" / str(api) / apk.with_suffix(".dm").name for api in (28, 31)}
    tandoor = {api: path for api, path in tandoor.items() if path.is_file()}
    assert set(tandoor.values()) == set((apk.parent / "profile").rglob("*.dm")), "Unexpected Tandoor .dm"
    assert gradle.keys() == tandoor.keys(), f"Different .dm API levels: Gradle {sorted(gradle)}, Tandoor {sorted(tandoor)}"
    return [reference, gradle.get(28, ""), gradle.get(31, ""), apk, tandoor.get(28, ""), tandoor.get(31, "")]


def sdk_classpath():
    lib = Path(os.environ["ANDROID_HOME"]) / "cmdline-tools" / os.getenv("TANDOOR_CMDLINE_TOOLS", "latest") / "lib"
    return os.pathsep.join(str(lib / f"{tool}-classpath.jar") for tool in ("apkanalyzer", "profgen"))


def compare_code_profiles(reference, apk):
    helper = Path(__file__).with_name("ReleaseParity.java")
    subprocess.run(["java", "-Xmx2g", "-cp", sdk_classpath(), helper, *sidecars(reference, apk)], check=True)


def mapping_entries(mapping):
    names = set()
    compose = Counter()
    group = False
    with mapping.open() as lines:
        for line in lines:
            if not line.startswith((" ", "#")) and " -> " in line and line.rstrip().endswith(":"):
                names.add(line.split(" -> ", 1)[0])
                group = line.strip() == "ComposeStackTrace -> $$compose:"
            elif group and line.startswith(" ") and " -> " in line:
                compose[line.strip()] += 1
    assert any(n.startswith("com.duckduckgo.app.") for n in names), mapping
    return names, compose


def rules(file):
    # Origins, comments and rule order vary with the checkout. Keep the
    # continuation lines, including member specifications and attributes.
    lines = [line.split("#", 1)[0].strip() for line in file.read_text().splitlines()]
    chunks = re.split(r"\n(?=-)", "\n".join(filter(None, lines)))
    return {" ".join(chunk.split()) for chunk in chunks}


def compare_shrinker(mapping, app):
    keep, groups = mapping_entries(mapping / "mapping.txt")
    kept, generated = mapping_entries(app / "mapping.txt")
    print(f"R8 class names: {len(keep & kept)} shared, {len(keep - kept)} Gradle only, {len(kept - keep)} Tandoor only")
    assert keep == kept, sorted(keep ^ kept)[:20]
    assert groups and groups == generated, (list(groups - generated)[:3], list(generated - groups)[:3])
    print(f"Identical Compose stack trace entries: {sum(groups.values())}")
    for name, read in (("configuration.txt", rules), ("seeds.txt", lambda path: set(path.read_text().splitlines()))):
        expected = read(mapping / name)
        actual = read(app / "r8" / name)
        assert expected and expected == actual, (name, sorted(expected ^ actual)[:10])
        print(f"Identical {name} entries: {len(actual)}")


def inventory(apk):
    with ZipFile(apk) as archive:
        names = set(archive.namelist())
        assert "classes.dex" in names and "resources.arsc" in names
        assert len(names) == len(archive.infolist())
        assert not any(s.startswith("META-INF/") and s.endswith((".RSA", ".EC", ".DSA", ".SF")) for s in names)
        native = {s: hashlib.sha256(archive.read(s)).hexdigest() for s in names if s.startswith("lib/")}
        abis = {s.split("/")[1] for s in native if s.endswith("/libhttps-bloom-lib.so")}
        assert abis == {"arm64-v8a", "armeabi-v7a", "x86", "x86_64"}, abis
        for name in ("assets/dexopt/baseline.prof", "assets/dexopt/baseline.profm"):
            assert archive.getinfo(name).file_size > 0, name
        methods = {s: archive.getinfo(s).compress_type for s in names}
        return {s for s in names if not re.fullmatch(r"classes[0-9]*\.dex", s)}, native, methods


def compare(gradle, apk, variant):
    store = variant.removesuffix("Release")
    outputs = gradle / "app/build/outputs"
    reference, = (outputs / "apk" / store / "release").glob("*.apk")
    assert identity(reference) == identity(apk), "Package, version or supported SDKs differ"
    expected, libraries, methods = inventory(reference)
    actual, native, packed = inventory(apk)
    print(f"Non-dex entries: Gradle {len(expected)}, Tandoor {len(actual)}")
    print(f"Identical native libraries: {sum(native.get(k) == v for k, v in libraries.items())}/{len(libraries)}")
    assert libraries == native, sorted(k for k in libraries.keys() | native.keys() if libraries.get(k) != native.get(k))
    assert expected == actual, sorted(expected ^ actual)[:40]
    different = sorted(s for s in expected if methods[s] != packed[s])
    assert not different, f"Different compression for {len(different)} entries: {different[:10]}"
    compare_shrinker(outputs / "mapping" / variant, apk.parent)
    try:
        compare_resources(reference, apk)
    finally:
        # Keep dex/profile diagnostics visible even with a resource mismatch.
        compare_code_profiles(reference, apk)


def run(source, workspace, variant):
    # The upstream build looks under HOME for its CI release keystores and
    # version overrides. Use a clean home for both sides of the comparison.
    os.environ.setdefault("GRADLE_USER_HOME", str(Path.home() / ".gradle"))
    os.environ.setdefault("TANDOOR_STORE", str(Path.home() / ".cache/tandoor"))
    home = workspace / "home"
    home.mkdir()
    os.environ["HOME"] = str(home)
    reference = workspace / "reference"
    root = workspace / "migrated"
    task = ":app:assemble" + variant[0].upper() + variant[1:]
    # Keep only the reference outputs while Tandoor builds. Both full build
    # trees together can exhaust the free space on a hosted runner.
    with TemporaryDirectory(dir=workspace) as clone:
        gradle = Path(clone)
        checkout(source, gradle, RELEASE_REVISION)
        subprocess.run(["./gradlew", "--no-configuration-cache", "--no-scan", "--max-workers=2", "--quiet", task],
                       cwd=gradle, check=True)
        (reference / "app/build").mkdir(parents=True)
        shutil.move(gradle / "app/build/outputs", reference / "app/build/outputs")
    print(f"Gradle built {variant}. Starting the strict migration.", flush=True)
    prepare(source, root, variant, RELEASE_REVISION)
    lock = (root / "tandoor.lock").read_bytes()
    flags = ["--once", "--locked"]
    cold = tandoor(root, variant, "build", *flags)
    assert not cold["signed"] and cold["steps"]
    apk = root / cold["apk"]
    print(f"Tandoor built {variant} in {cold['seconds']:.1f}s", flush=True)
    compare(reference, apk, variant)
    digest = hashlib.sha256(apk.read_bytes()).digest()
    warm = tandoor(root, variant, "build", *flags, "--offline")
    assert not warm["steps"], warm["steps"][:5]
    assert digest == hashlib.sha256(apk.read_bytes()).digest()
    assert (root / "tandoor.lock").read_bytes() == lock
    print(f"Unchanged offline build ran zero of {warm['planned']} steps and preserved APK and lock")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--variant", choices=["fdroidRelease", "playRelease"], default="fdroidRelease")
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        run(args.source.resolve(), Path(temp).resolve(), args.variant)
