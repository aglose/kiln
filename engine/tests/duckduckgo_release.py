"""Compare an unsigned DuckDuckGo release with the pinned Gradle build."""
import argparse
from collections import Counter
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from duckduckgo_build import checkout, kiln, prepare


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


def manifest(apk):
    aapt = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0/aapt2"
    tree = subprocess.check_output([aapt, "dump", "xmltree", apk, "--file", "AndroidManifest.xml"], text=True)
    return re.sub(r"\(line=\d+\)", "", tree)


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
    print(f"R8 class names: {len(keep & kept)} shared, {len(keep - kept)} Gradle only, {len(kept - keep)} Kiln only")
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
    assert manifest(reference) == manifest(apk), "Decoded manifests differ"
    expected, libraries, methods = inventory(reference)
    actual, native, packed = inventory(apk)
    print(f"Non-dex entries: Gradle {len(expected)}, Kiln {len(actual)}")
    print(f"Identical native libraries: {sum(native.get(k) == v for k, v in libraries.items())}/{len(libraries)}")
    assert libraries == native, sorted(k for k in libraries.keys() | native.keys() if libraries.get(k) != native.get(k))
    assert expected == actual, sorted(expected ^ actual)[:40]
    different = sorted(s for s in expected if methods[s] != packed[s])
    assert not different, f"Different compression for {len(different)} entries: {different[:10]}"
    compare_shrinker(outputs / "mapping" / variant, apk.parent)


def run(source, workspace, variant):
    # The upstream build looks under HOME for its CI release keystores and
    # version overrides. Use a clean home for both sides of the comparison.
    os.environ.setdefault("GRADLE_USER_HOME", str(Path.home() / ".gradle"))
    os.environ.setdefault("KILN_STORE", str(Path.home() / ".cache/kiln"))
    home = workspace / "home"
    home.mkdir()
    os.environ["HOME"] = str(home)
    reference = workspace / "reference"
    root = workspace / "migrated"
    task = ":app:assemble" + variant[0].upper() + variant[1:]
    # Keep only the reference outputs while Kiln builds. Both full build
    # trees together can exhaust the free space on a hosted runner.
    with TemporaryDirectory(dir=workspace) as clone:
        gradle = Path(clone)
        checkout(source, gradle)
        subprocess.run(["./gradlew", "--no-configuration-cache", "--no-scan", "--max-workers=2", "--quiet", task],
                       cwd=gradle, check=True)
        (reference / "app/build").mkdir(parents=True)
        shutil.move(gradle / "app/build/outputs", reference / "app/build/outputs")
    print(f"Gradle built {variant}. Starting the strict migration.", flush=True)
    prepare(source, root, variant)
    lock = (root / "kiln.lock").read_bytes()
    flags = ["--once", "--locked"]
    cold = kiln(root, variant, "build", *flags)
    assert not cold["signed"] and cold["steps"]
    apk = root / cold["apk"]
    print(f"Kiln built {variant} in {cold['seconds']:.1f}s", flush=True)
    compare(reference, apk, variant)
    digest = hashlib.sha256(apk.read_bytes()).digest()
    warm = kiln(root, variant, "build", *flags, "--offline")
    assert not warm["steps"], warm["steps"][:5]
    assert digest == hashlib.sha256(apk.read_bytes()).digest()
    assert (root / "kiln.lock").read_bytes() == lock
    print(f"Unchanged offline build ran zero of {warm['planned']} steps and preserved APK and lock")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--variant", choices=["fdroidRelease", "playRelease"], default="fdroidRelease")
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        run(args.source.resolve(), Path(temp).resolve(), args.variant)
