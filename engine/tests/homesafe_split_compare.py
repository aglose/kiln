"""Compare bundletool device outputs for two statically qualified base-only AABs."""
import hashlib
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
from xml.etree import ElementTree as ET
from zipfile import BadZipFile, ZipFile
import zlib

from homesafe import Blocked
from homesafe_split_text import parse_text
from homesafe_release import (
    ANDROID_NS, KNOWN_ABIS, LAUNCHER_CATEGORY, MAIN_ACTION, _proto_fields,
    _resolve_component, validate_expected_identity,
)

ABI_SPLITS = {"config." + abi.replace("-", "_"): abi for abi in KNOWN_ABIS}


def _entries(archive):
    names = set()
    for info in archive.infolist():
        name = info.filename
        if (name in names or name != info.orig_filename or "\\" in name or ":" in name
                or any(part in ("", ".", "..") for part in name.split("/"))
                or stat.S_ISLNK(info.external_attr >> 16) or info.flag_bits & 1):
            raise Blocked("unsafe or duplicate split archive entry")
        names.add(name)
    return names


def _one(message, field):
    matches = [(kind, value) for number, kind, value in _proto_fields(message) if number == field]
    if len(matches) != 1 or matches[0][0] != 2:
        raise Blocked("missing or ambiguous split table field")
    return matches[0][1]


def _inventory(archive, package):
    # bundletool 1.18.3 commands.proto: BuildApksResult -> Variant -> ApkSet.
    # This gate supports exactly one device variant and one base module.
    entries = _entries(archive)
    if "toc.pb" not in entries:
        raise Blocked("missing split table")
    toc = archive.read("toc.pb")
    apk_set = _one(_one(toc, 1), 2)
    if (_one(toc, 4) != package.encode() or _one(_one(apk_set, 1), 1) != b"base"
            or any(field == 3 for field, _, _ in _proto_fields(toc))):
        raise Blocked("unexpected split package or module")
    splits = {}
    for field, kind, description in _proto_fields(apk_set):
        if field != 2:
            continue
        if kind != 2 or any(4 <= number <= 9 for number, _, _ in _proto_fields(description)):
            raise Blocked("unsupported APK description")
        path = _one(description, 2).decode("ascii")
        metadata = _one(description, 3)
        if path == "splits/base-master.apk":
            if list(_proto_fields(metadata)) != [(2, 0, 1)]:
                raise Blocked("invalid master split")
            split = ""
        else:
            split = _one(metadata, 1).decode("ascii")
            if (not re.fullmatch(r"config\.[A-Za-z0-9_]+", split)
                    or path != f"splits/base-{split[7:]}.apk"
                    or any(number == 2 for number, _, _ in _proto_fields(metadata))):
                raise Blocked("invalid config split")
        if split in splits:
            raise Blocked("duplicate split identity")
        splits[split] = path
    if "" not in splits or len(splits) < 2 or entries != {"toc.pb", *splits.values()}:
        raise Blocked("incomplete or unexpected split inventory")
    return splits


def _sdk(work, env, args, stage):
    try:
        result = subprocess.run(args, cwd=work, env=env, timeout=120, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        raise Blocked(f"{stage} timed out") from None
    if result.returncode:
        raise Blocked(f"{stage} failed")
    return result.stdout


def _manifest_tree(output):
    # aapt2 xmltree represents ancestry by indentation. Keep only launcher attributes.
    root = ET.Element("root")
    stack = [(-1, root)]
    for line in output.decode("utf-8").splitlines():
        element = re.fullmatch(r"( *)E: (\S+)(?: \(line=\d+\))?", line)
        attr = re.fullmatch(r"( *)A: ([^\s=(]+)(?:\([^)]*\))?=(.*)", line)
        if not element and not attr:
            if line.strip() and not line.lstrip().startswith("N: "):
                raise Blocked("malformed split manifest tree")
            continue
        indent = len((element or attr)[1])
        while stack[-1][0] >= indent:
            stack.pop()
        parent = stack[-1][1]
        if element:
            stack.append((indent, ET.SubElement(parent, element[2])))
            continue
        name = attr[2]
        if name.startswith((ANDROID_NS + ":", "android:")):
            name = name.rsplit(":", 1)[1]
            if name not in ("name", "enabled", "exported", "targetActivity"):
                continue
        elif name != "package":
            continue
        if parent is root or name in parent.attrib:
            raise Blocked("ambiguous split manifest attribute")
        value = re.fullmatch(r'"([^"]*)"(?: \(Raw: "[^"]*"\))?', attr[3])
        parent.set(name, value[1] if value else attr[3])
    return root


def _flag(component, key, default):
    value = component.get(key)
    if value is None:
        return default
    if value in ("true", "(type 0x12)0xffffffff", "(type 0x12)0x1"):
        return True
    if value in ("false", "(type 0x12)0x0"):
        return False
    raise Blocked("invalid split launcher flag")


def _launcher(output, package):
    tree = _manifest_tree(output)
    apps = tree.findall("manifest/application")
    if (len(tree) != 1 or tree[0].get("package") != package or len(apps) != 1
            or not _flag(apps[0], "enabled", True)):
        raise Blocked("invalid split application")

    def component(value):
        if not re.fullmatch(r"\.?[\w$]+(?:\.[\w$]+)*", value):
            raise Blocked("invalid split component name")
        return _resolve_component(package, value)

    launchers = []
    components = {}
    for node in apps[0]:
        if node.tag not in ("activity", "activity-alias"):
            continue
        name = component(node.get("name", ""))
        if name in components:
            raise Blocked("duplicate split component")
        components[name] = node
        if not any(intent.find(f"action[@name='{MAIN_ACTION}']") is not None
                   and intent.find(f"category[@name='{LAUNCHER_CATEGORY}']") is not None
                   for intent in node.findall("intent-filter")):
            continue
        if not _flag(node, "enabled", True) or not _flag(node, "exported", False):
            continue
        # Android requires an alias target to be an activity declared before it.
        target = component(node.get("targetActivity", "")) if node.tag == "activity-alias" else name
        activity = components.get(target)
        if activity is None or activity.tag != "activity" or not _flag(activity, "enabled", True):
            raise Blocked("invalid split launcher target")
        launchers.append((name, target))
    if len(launchers) != 1:
        raise Blocked("expected one enabled split launcher")
    return launchers[0]


def _verify(apk, env, package, version, split):
    tools = Path(env["ANDROID_HOME"]) / "build-tools/36.0.0"
    certs = _sdk(apk.parent, env, [
        Path(env["JAVA_HOME"]) / "bin/java", "-Xmx512m", "-XX:ActiveProcessorCount=2",
        "-Duser.home=" + env["HOME"],
        "-Djava.io.tmpdir=" + env["TMPDIR"], "-jar", tools / "lib/apksigner.jar",
        "verify", "--print-certs", apk,
    ], "split APK signature verification")
    signers = re.findall(rb"^Signer #(\d+) certificate SHA-256 digest: (.*)$", certs, re.M)
    if len(signers) != 1 or signers[0][0] != b"1" or not re.fullmatch(rb"[a-fA-F0-9]{64}", signers[0][1]):
        raise Blocked("missing or ambiguous split signer")

    badging = _sdk(apk.parent, env, [tools / "aapt2", "dump", "badging", apk], "split APK badging")
    packages = re.findall(rb"^package: (.*)$", badging, re.M)
    if len(packages) != 1:
        raise Blocked("missing or ambiguous split package")
    item = packages[0]
    if (not item.startswith(f"name='{package}' versionCode='{version}' ".encode())
            or re.findall(rb" split='([^']*)'", item) != ([split.encode()] if split else [])):
        raise Blocked("unexpected APK package, version or split")
    launchers = re.findall(rb"^launchable-activity: name='([\w.$]+)'", badging, re.M)
    launcher = None
    if not split:
        # Badging can omit activity aliases. Check the actual MAIN/LAUNCHER filter.
        tree = _sdk(apk.parent, env, [tools / "aapt2", "dump", "xmltree", apk, "--file",
                                     "AndroidManifest.xml"], "split APK manifest")
        launcher = _launcher(tree, package)
    if launchers and (not launcher or launchers != [launcher[0].encode()]):
        raise Blocked("unexpected split launcher inventory")
    return signers[0][1].lower(), launcher


def _digest(archive, name):
    digest = hashlib.sha256()
    with archive.open(name) as stream:
        while chunk := stream.read(1024 * 1024):
            digest.update(chunk)
    return digest.digest()


def _payload(apk, split):
    abi = ABI_SPLITS.get(split)
    libraries = {}
    assets = {}
    with ZipFile(apk) as archive:
        entries = _entries(archive)
        if "AndroidManifest.xml" not in entries or not archive.getinfo("AndroidManifest.xml").file_size:
            raise Blocked("missing split manifest")
        for name in entries:
            if name.startswith("assets/"):
                # ART profiles depend on the build's DEX and are qualified separately.
                profile = name in ("assets/dexopt/baseline.prof", "assets/dexopt/baseline.profm")
                assets[name] = (archive.getinfo(name).compress_type,
                                None if profile else _digest(archive, name))
                continue
            if not name.startswith("lib/"):
                continue
            if (not abi or not re.fullmatch(r"lib/[^/]+/[^/]+\.so", name)
                    or name.split("/")[1] != abi or not archive.getinfo(name).file_size):
                raise Blocked("unexpected split native library")
            libraries[name] = _digest(archive, name)
    if abi and not libraries:
        raise Blocked("empty native split")
    return libraries, assets, "resources.arsc" in entries


def _require_locales(text, locales):
    for locale in locales:
        # HomeSafe's English split contains regional qualifiers such as en-rGB.
        rows = text.get("config." + locale, {})
        if not any(re.match(rf"      \({locale}(?:-r[A-Z]{{2}})?\) ", line)
                   for values in rows.values() for line in values):
            raise Blocked("missing localized split text")


def compare_archives(ref_apks, cand_apks, *, abi, expected_package, expected_version_code, env, required_locales=()):
    """Return the number of verified APKs per side. Both builds use one fresh key."""
    validate_expected_identity(expected_package, expected_version_code)
    if not expected_package or not expected_version_code or (abi is not None and abi not in KNOWN_ABIS):
        raise Blocked("missing or invalid split identity")
    if (not isinstance(required_locales, (list, tuple))
            or any(locale not in ("en", "es") for locale in required_locales)
            or len(set(required_locales)) != len(required_locales)):
        raise Blocked("invalid required split locales")
    signer = None
    reference_text = None
    reference = None
    reference_assets = None
    try:
        with tempfile.TemporaryDirectory(dir=env["TMPDIR"]) as work:
            # Never use a ZIP path as a filesystem destination.
            apk = Path(work) / "split.apk"
            for source in (ref_apks, cand_apks):
                result = {}
                text = {}
                assets = {}
                with ZipFile(source) as archive:
                    inventory = _inventory(archive, expected_package)
                    selected = {ABI_SPLITS[key] for key in inventory if key in ABI_SPLITS}
                    if selected != ({abi} if abi else set()):
                        raise Blocked("unexpected selected native ABI")
                    for split, name in inventory.items():
                        with archive.open(name) as src, apk.open("wb") as dst:
                            shutil.copyfileobj(src, dst)
                        libs, assets[split], resources = _payload(apk, split)
                        cert, launchers = _verify(apk, env, expected_package, expected_version_code, split)
                        if signer is not None and signer != cert:
                            raise Blocked("split signer differs")
                        signer = cert
                        result[split] = (launchers, libs)
                        if resources:
                            aapt = Path(env["ANDROID_HOME"]) / "build-tools/36.0.0/aapt2"
                            output = _sdk(apk.parent, env, [aapt, "dump", "resources", apk], "split APK resources")
                            text[split] = parse_text(output, expected_package)
                _require_locales(text, required_locales)
                if reference is not None and reference != result:
                    raise Blocked("APK splits, launchers or native libraries differ")
                if reference_assets is not None and reference_assets != assets:
                    raise Blocked("split assets differ")
                if reference_text is not None and reference_text != text:
                    raise Blocked("split text resources differ")
                reference_text = text
                reference = result
                reference_assets = assets
            return len(reference)
    except (BadZipFile, OSError, KeyError, ValueError, RuntimeError, EOFError, zlib.error):
        raise Blocked("unreadable split archive or missing SDK tool") from None
