"""Strict private Android release AAB qualification gate.

Qualifies a Kiln-built release Android App Bundle (.aab) against a Gradle
reference release AAB using fail-closed static checks:
- Release identity (package, versionCode, versionName, SDK levels, non-debug
  package and manifest, launchable activities, normalized manifest XML,
  resources.pb package IDs, and BundleConfig.pb semantics).
- JAR signing verification via jarsigner, complete MANIFEST.MF strong-digest
  coverage, leaf signing certificate SHA-256 pinning via keytool against an
  explicit expected fingerprint, and rejection of Android debug certificates.
- Release payload, DEX header/version integrity, native.pb/assets.pb
  consistency, ABI inventory, and byte-for-byte native .so parity.
- R8 shrinking/obfuscation evidence: embedded r8.json, embedded proguard.map
  (including Compose stack trace entries and class-set parity), and external
  R8 report directories (binding mapping.txt to proguard.map, normalized
  configuration.txt rules, and seeds.txt when present).

Failure messages report only fixed labels, standard ABI names, and counts so
private paths, package names, class names, and credentials never reach logs.

Unverified runtime limits:
- Static structural, signing, ABI, and R8 parity does not prove bytecode or
  runtime execution equivalence.
- Play Store APK splitting (bundletool/Play delivery), Play App Signing
  re-signing, and device installation are not verified.
- Physical-device launch, UI flows, release crash symbolication, push delivery,
  and backend/Firebase integrations are not verified.
- Production key custody and store publishing remain outside this gate;
  passing this check does not authorize autonomous release publication.
"""
import argparse
from collections import Counter
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import shutil
import struct
import sys
import tempfile
from zipfile import BadZipFile, ZipFile

from homesafe import Blocked, checkout, kiln, run

ANDROID_NS = "http://schemas.android.com/apk/res/android"
MAIN_ACTION = "android.intent.action.MAIN"
LAUNCHER_CATEGORY = "android.intent.category.LAUNCHER"

PACKAGE_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+$")
HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")
COLON_HEX64_RE = re.compile(r"^[0-9a-fA-F]{2}(?::[0-9a-fA-F]{2}){31}$")
MODULE_DEX_RE = re.compile(r"^([^/]+)/dex/classes(?:[2-9]|[1-9][0-9]+)?\.dex$")
MODULE_LIB_RE = re.compile(r"^([^/]+)/lib/([^/]+)/[^/]+\.so$")
SIG_SF_RE = re.compile(r"^META-INF/([^/]+)\.SF$", re.IGNORECASE)
SIG_BLOCK_RE = re.compile(r"^META-INF/([^/]+)\.(?:RSA|DSA|EC)$", re.IGNORECASE)
DEBUG_CERT_RE = re.compile(r"\bCN\s*=\s*[^,\n]*?\bDebug\b", re.IGNORECASE)
SHA256_LINE_RE = re.compile(
    r"^\s*SHA-?256\s*:\s*([0-9a-fA-F]{2}(?::[0-9a-fA-F]{2}){31}|[0-9a-fA-F]{64})\s*$",
    re.MULTILINE,
)

ABI_ENUM_TO_NAME = {
    1: "armeabi",
    2: "armeabi-v7a",
    3: "arm64-v8a",
    4: "x86",
    5: "x86_64",
    6: "mips",
    7: "mips64",
    8: "riscv64",
}
KNOWN_ABIS = frozenset(ABI_ENUM_TO_NAME.values())

R8_METADATA_ENTRY = "BUNDLE-METADATA/com.android.tools/r8.json"
D8_METADATA_ENTRY = "BUNDLE-METADATA/com.android.tools/d8.json"
PROGUARD_MAP_ENTRY = "BUNDLE-METADATA/com.android.tools.build.obfuscation/proguard.map"
PROFILE_ENTRY = "BUNDLE-METADATA/com.android.tools.build.profiles/baseline.prof"
PROFILE_META_ENTRY = "BUNDLE-METADATA/com.android.tools.build.profiles/baseline.profm"
APP_METADATA_ENTRY = "BUNDLE-METADATA/com.android.tools.build.gradle/app-metadata.properties"
DEBUG_SYMBOLS_PREFIX = "BUNDLE-METADATA/com.android.tools.build.debugsymbols/"

# Only match actionable JDK jarsigner warnings/errors (never loose words that
# can appear in ZIP entry names or benign self-signed/no-timestamp notices).
JARSIGNER_ACTIONABLE_WARNINGS = (
    ("unsigned", re.compile(r"\bjar is unsigned\b", re.IGNORECASE)),
    ("unsigned entries", re.compile(r"\bcontains unsigned entries\b", re.IGNORECASE)),
    ("treated as unsigned", re.compile(r"\btreated as unsigned\b", re.IGNORECASE)),
    (
        "disabled algorithm",
        re.compile(r"\b(?:signed (?:using|with) a (?:weak|disabled) algorithm|algorithm is disabled)\b", re.IGNORECASE),
    ),
    ("weak algorithm", re.compile(r"\bis considered a security risk\b", re.IGNORECASE)),
    ("expired certificate", re.compile(r"\bcertificate has expired\b", re.IGNORECASE)),
    ("not yet valid certificate", re.compile(r"\bcertificate is not yet valid\b", re.IGNORECASE)),
    ("revoked certificate", re.compile(r"\bcertificate has been revoked\b", re.IGNORECASE)),
    ("verification error", re.compile(r"\b(?:cannot be verified|securityexception)\b", re.IGNORECASE)),
)

UNVERIFIED_RUNTIME_LIMITS = (
    "Bytecode and runtime execution equivalence are not verified (static AAB structural, signing, ABI, and R8 evidence only).",
    "Play Store APK splitting (bundletool/Play delivery), Play App Signing re-signing, and device installation are not verified.",
    "Physical-device launch, UI flows, release crash symbolication, push delivery, and backend/Firebase integrations are not verified.",
    "Production key custody and store publishing remain outside this gate; passing this check does not authorize autonomous release publication.",
)

MAX_PROTO_DEPTH = 64


def normalize_fingerprint(value):
    if not isinstance(value, str):
        raise Blocked("invalid expected signing certificate SHA-256 fingerprint")
    cleaned = value.strip()
    for prefix in ("sha256:", "sha-256:"):
        if cleaned.lower().startswith(prefix):
            cleaned = cleaned[len(prefix):].strip()
            break
    if COLON_HEX64_RE.fullmatch(cleaned):
        return cleaned.replace(":", "").lower()
    if HEX64_RE.fullmatch(cleaned):
        return cleaned.lower()
    raise Blocked("invalid expected signing certificate SHA-256 fingerprint")


def load_expected_fingerprint(fingerprint=None, fingerprint_file=None):
    if (fingerprint is None) == (fingerprint_file is None):
        raise Blocked("expected exactly one of expected_cert_sha256 or expected_cert_sha256_file")
    if fingerprint_file is not None:
        path = Path(fingerprint_file)
        if not path.is_file():
            raise Blocked("expected signing certificate fingerprint file not found")
        try:
            lines = [line.strip() for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
        except (OSError, UnicodeDecodeError):
            raise Blocked("unreadable expected signing certificate fingerprint file") from None
        if len(lines) != 1:
            raise Blocked("expected signing certificate fingerprint file must contain one fingerprint")
        return normalize_fingerprint(lines[0])
    return normalize_fingerprint(fingerprint)


def normalize_expected_abis(abis):
    if abis is None:
        return None
    raw = [part.strip() for part in abis.split(",")] if isinstance(abis, str) else [str(part).strip() for part in abis]
    if not raw or any(not item for item in raw):
        raise Blocked("invalid expected ABI list")
    unknown = sorted(set(raw) - KNOWN_ABIS)
    if unknown:
        raise Blocked(f"unknown expected ABI count={len(unknown)}")
    return frozenset(raw)


def validate_expected_identity(expected_package=None, expected_version_code=None, expected_version_name=None):
    if expected_package is not None:
        if not isinstance(expected_package, str) or not PACKAGE_RE.fullmatch(expected_package):
            raise Blocked("invalid expected package name")
        if expected_package.endswith(".debug"):
            raise Blocked("expected release package must not use .debug suffix")
    if expected_version_code is not None:
        if isinstance(expected_version_code, bool) or not isinstance(expected_version_code, int) or expected_version_code < 1:
            raise Blocked("invalid expected versionCode")
    if expected_version_name is not None:
        if not isinstance(expected_version_name, str) or not expected_version_name.strip():
            raise Blocked("invalid expected versionName")


# ---- Bounded pure-Python protobuf decoding (fail closed on malformed bytes) ----

def _proto_fields(data):
    if not isinstance(data, (bytes, bytearray, memoryview)):
        raise Blocked("malformed protobuf payload")
    mv = memoryview(data)
    length = len(mv)
    i = 0

    def read_varint(pos):
        value = 0
        shift = 0
        while True:
            if pos >= length or shift > 63:
                raise Blocked("malformed protobuf varint")
            byte = mv[pos]
            pos += 1
            value |= (byte & 0x7F) << shift
            if byte < 0x80:
                return value, pos
            shift += 7

    while i < length:
        tag, i = read_varint(i)
        field_num = tag >> 3
        wire_type = tag & 7
        if field_num == 0:
            raise Blocked("malformed protobuf field number")
        if wire_type == 0:
            val, i = read_varint(i)
            yield field_num, wire_type, val
        elif wire_type == 1:
            if i + 8 > length:
                raise Blocked("truncated protobuf fixed64")
            yield field_num, wire_type, bytes(mv[i:i + 8])
            i += 8
        elif wire_type == 2:
            size, i = read_varint(i)
            if i + size > length:
                raise Blocked("truncated protobuf length-delimited field")
            yield field_num, wire_type, bytes(mv[i:i + size])
            i += size
        elif wire_type == 5:
            if i + 4 > length:
                raise Blocked("truncated protobuf fixed32")
            yield field_num, wire_type, bytes(mv[i:i + 4])
            i += 4
        else:
            raise Blocked("unsupported protobuf wire type")


def _decode_utf8(raw):
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        raise Blocked("invalid UTF-8 in protobuf field") from None


def _decode_primitive(data):
    for field_num, wire_type, val in _proto_fields(data):
        if field_num == 3 and wire_type == 5:
            return ("float", struct.unpack("<f", val)[0])
        if field_num in (4, 5, 7, 9, 10, 11, 12) and wire_type == 0:
            return (f"u{field_num}", int(val))
        if field_num == 6 and wire_type == 0:
            signed = val - (1 << 64) if val >= (1 << 63) else val
            if signed >= (1 << 31):
                signed -= (1 << 32)
            return ("int", int(signed))
        if field_num == 8 and wire_type == 0:
            return ("bool", bool(val))
        if field_num in (1, 2):
            return (f"special_{field_num}", True)
    return None


def _decode_compiled_item(data):
    for field_num, wire_type, val in _proto_fields(data):
        if wire_type != 2:
            continue
        if field_num == 7:
            return ("prim", _decode_primitive(val))
        if field_num in (1, 2, 3, 4, 5, 6):
            return (f"item_{field_num}", val)
    return None


def _decode_xml_attribute(data):
    ns, name, value, res_id, compiled = "", "", "", 0, None
    for field_num, wire_type, val in _proto_fields(data):
        if field_num == 1 and wire_type == 2:
            ns = _decode_utf8(val)
        elif field_num == 2 and wire_type == 2:
            name = _decode_utf8(val)
        elif field_num == 3 and wire_type == 2:
            value = _decode_utf8(val)
        elif field_num == 4:
            continue  # SourcePosition excluded
        elif field_num == 5 and wire_type == 0:
            res_id = int(val)
        elif field_num == 6 and wire_type == 2:
            compiled = _decode_compiled_item(val)
    if not name:
        raise Blocked("malformed proto XML attribute")
    return (ns, name, value, res_id, compiled)


def _decode_xml_element(data, depth):
    if depth > MAX_PROTO_DEPTH:
        raise Blocked("proto XML nesting exceeds limit")
    ns_uri, name, attrs, children = "", "", [], []
    for field_num, wire_type, val in _proto_fields(data):
        if field_num == 1:
            continue
        elif field_num == 2 and wire_type == 2:
            ns_uri = _decode_utf8(val)
        elif field_num == 3 and wire_type == 2:
            name = _decode_utf8(val)
        elif field_num == 4 and wire_type == 2:
            attrs.append(_decode_xml_attribute(val))
        elif field_num == 5 and wire_type == 2:
            child = _decode_xml_node(val, depth + 1)
            if child is not None:
                children.append(child)
    if not name:
        raise Blocked("malformed proto XML element")
    attrs.sort(key=lambda a: (a[0], a[1], a[2], a[3]))
    return ("E", ns_uri, name, tuple(attrs), tuple(children))


def _decode_xml_node(data, depth=0):
    if depth > MAX_PROTO_DEPTH:
        raise Blocked("proto XML nesting exceeds limit")
    element_node = None
    text_node = None
    for field_num, wire_type, val in _proto_fields(data):
        if field_num == 1 and wire_type == 2:
            element_node = _decode_xml_element(val, depth + 1)
        elif field_num == 2 and wire_type == 2:
            text = _decode_utf8(val)
            if text.strip():
                text_node = ("T", text)
        elif field_num == 3:
            continue  # SourcePosition excluded
    return element_node if element_node is not None else text_node


def parse_xml_root(data):
    node = _decode_xml_node(data, 0)
    if node is None or node[0] != "E":
        raise Blocked("invalid proto XML root element")
    return node


def _attr_map(elem):
    return {(ns, name): (val, compiled) for ns, name, val, _res_id, compiled in elem[3]}


def _attr_str(attrs, ns, name):
    entry = attrs.get((ns, name))
    if entry is None:
        return None
    val, compiled = entry
    if val != "":
        return val
    if compiled and compiled[0] == "prim" and compiled[1] is not None:
        kind, pval = compiled[1]
        if kind == "bool":
            return "true" if pval else "false"
        if kind in ("int", "u7"):
            return str(pval)
    return None


def _attr_int(attrs, ns, name):
    entry = attrs.get((ns, name))
    if entry is None:
        return None
    val, compiled = entry
    if compiled and compiled[0] == "prim" and compiled[1] is not None:
        kind, pval = compiled[1]
        if kind in ("int", "u7"):
            return int(pval)
    if val != "":
        try:
            return int(val, 0)
        except ValueError:
            return None
    return None


def _attr_is_true(attrs, ns, name):
    entry = attrs.get((ns, name))
    if entry is None:
        return False
    val, compiled = entry
    if compiled and compiled[0] == "prim" and compiled[1] is not None:
        kind, pval = compiled[1]
        if kind == "bool":
            return bool(pval)
        if kind in ("int", "u7"):
            return pval != 0
    lower = val.strip().lower()
    if lower in ("true", "1", "-1", "0xffffffff"):
        return True
    if lower in ("false", "0", ""):
        return False
    raise Blocked("unrecognized boolean value in manifest attribute")


def _child_elements(elem, name=None):
    return [c for c in elem[4] if c[0] == "E" and (name is None or c[2] == name)]


def _resolve_component(package, name):
    if name.startswith("."):
        return package + name
    if "." not in name:
        return f"{package}.{name}"
    return name


def parse_manifest_identity(data):
    root = parse_xml_root(data)
    if root[2] != "manifest":
        raise Blocked("base manifest root element is not manifest")
    root_attrs = _attr_map(root)
    package = _attr_str(root_attrs, "", "package")
    if not package or not PACKAGE_RE.fullmatch(package):
        raise Blocked("missing or invalid release package identity")
    if package.endswith(".debug"):
        raise Blocked("release manifest uses .debug package suffix")
    version_code = _attr_int(root_attrs, ANDROID_NS, "versionCode")
    if version_code is None or version_code < 1:
        raise Blocked("missing or invalid release versionCode")
    version_name = _attr_str(root_attrs, ANDROID_NS, "versionName")
    if not version_name:
        raise Blocked("missing release versionName")

    uses_sdks = _child_elements(root, "uses-sdk")
    if not uses_sdks:
        raise Blocked("missing uses-sdk in release manifest")
    min_sdk = target_sdk = None
    for sdk_node in uses_sdks:
        sdk_attrs = _attr_map(sdk_node)
        if min_sdk is None:
            min_sdk = _attr_int(sdk_attrs, ANDROID_NS, "minSdkVersion")
        if target_sdk is None:
            target_sdk = _attr_int(sdk_attrs, ANDROID_NS, "targetSdkVersion")
    if min_sdk is None or min_sdk < 1 or target_sdk is None or target_sdk < min_sdk:
        raise Blocked("missing or invalid SDK levels in release manifest")

    apps = _child_elements(root, "application")
    if len(apps) != 1:
        raise Blocked("expected exactly one application element in release manifest")
    app = apps[0]
    app_attrs = _attr_map(app)
    if _attr_is_true(app_attrs, ANDROID_NS, "debuggable"):
        raise Blocked("release manifest has android:debuggable=true")
    if _attr_is_true(app_attrs, ANDROID_NS, "testOnly"):
        raise Blocked("release manifest has android:testOnly=true")

    launchers = set()
    for tag in ("activity", "activity-alias"):
        for comp in _child_elements(app, tag):
            comp_name = _attr_str(_attr_map(comp), ANDROID_NS, "name")
            if not comp_name:
                continue
            for flt in _child_elements(comp, "intent-filter"):
                actions = {_attr_str(_attr_map(a), ANDROID_NS, "name") for a in _child_elements(flt, "action")}
                categories = {_attr_str(_attr_map(c), ANDROID_NS, "name") for c in _child_elements(flt, "category")}
                if MAIN_ACTION in actions and LAUNCHER_CATEGORY in categories:
                    launchers.add(_resolve_component(package, comp_name))
    if not launchers:
        raise Blocked("missing launchable activity in release manifest")

    return {
        "package": package,
        "version_code": version_code,
        "version_name": version_name,
        "min_sdk": min_sdk,
        "target_sdk": target_sdk,
        "launchers": tuple(sorted(launchers)),
        "tree": root,
    }


def parse_resources_package_ids(data):
    packages = {}
    for field_num, wire_type, val in _proto_fields(data):
        if field_num != 2 or wire_type != 2:
            continue
        pkg_id = pkg_name = None
        for p_num, p_wire, p_val in _proto_fields(val):
            if p_num == 1 and p_wire == 2:
                for id_num, id_wire, id_val in _proto_fields(p_val):
                    if id_num == 1 and id_wire == 0:
                        pkg_id = int(id_val)
            elif p_num == 2 and p_wire == 2:
                pkg_name = _decode_utf8(p_val)
        if pkg_name is None or pkg_id is None:
            raise Blocked("malformed resources.pb package entry")
        if pkg_name in packages:
            raise Blocked("duplicate package entry in resources.pb")
        packages[pkg_name] = pkg_id
    if not packages:
        raise Blocked("empty resources.pb package table")
    return packages


def parse_bundle_config(data):
    if not data:
        raise Blocked("empty BundleConfig.pb")
    splits, uncompress_native, store_archive, uncompressed_globs = [], (False, 0), None, []
    for field_num, wire_type, val in _proto_fields(data):
        if field_num == 2 and wire_type == 2:
            for opt_num, opt_wire, opt_val in _proto_fields(val):
                if opt_num == 1 and opt_wire == 2:
                    for sc_num, sc_wire, sc_val in _proto_fields(opt_val):
                        if sc_num == 1 and sc_wire == 2:
                            dim, negate = 0, False
                            for d_num, d_wire, d_val in _proto_fields(sc_val):
                                if d_num == 1 and d_wire == 0:
                                    dim = int(d_val)
                                elif d_num == 2 and d_wire == 0:
                                    negate = bool(d_val)
                            splits.append((dim, negate))
                elif opt_num == 2 and opt_wire == 2:
                    enabled, alignment = False, 0
                    for n_num, n_wire, n_val in _proto_fields(opt_val):
                        if n_num == 1 and n_wire == 0:
                            enabled = bool(n_val)
                        elif n_num == 2 and n_wire == 0:
                            alignment = int(n_val)
                    uncompress_native = (enabled, alignment)
                elif opt_num == 6 and opt_wire == 2:
                    enabled = False
                    for a_num, a_wire, a_val in _proto_fields(opt_val):
                        if a_num == 1 and a_wire == 0:
                            enabled = bool(a_val)
                    store_archive = enabled
        elif field_num == 3 and wire_type == 2:
            for c_num, c_wire, c_val in _proto_fields(val):
                if c_num == 1 and c_wire == 2:
                    uncompressed_globs.append(_decode_utf8(c_val))
    return (tuple(sorted(splits)), uncompress_native, store_archive, tuple(sorted(set(uncompressed_globs))))


def parse_native_pb(data):
    directories = {}
    for field_num, wire_type, val in _proto_fields(data):
        if field_num != 1 or wire_type != 2:
            continue
        path = abi_enum = None
        for d_num, d_wire, d_val in _proto_fields(val):
            if d_num == 1 and d_wire == 2:
                path = _decode_utf8(d_val)
            elif d_num == 2 and d_wire == 2:
                for t_num, t_wire, t_val in _proto_fields(d_val):
                    if t_num == 1 and t_wire == 2:
                        for a_num, a_wire, a_val in _proto_fields(t_val):
                            if a_num == 1 and a_wire == 0:
                                abi_enum = int(a_val)
        if not path or abi_enum not in ABI_ENUM_TO_NAME:
            raise Blocked("malformed native.pb ABI entry")
        abi_name = ABI_ENUM_TO_NAME[abi_enum]
        if path != f"lib/{abi_name}":
            raise Blocked("native.pb directory does not match ABI targeting")
        if path in directories:
            raise Blocked("duplicate directory in native.pb")
        directories[path] = abi_name
    return directories


def parse_assets_pb(data):
    directories = set()
    for field_num, wire_type, val in _proto_fields(data):
        if field_num != 1 or wire_type != 2:
            continue
        path = None
        for d_num, d_wire, d_val in _proto_fields(val):
            if d_num == 1 and d_wire == 2:
                path = _decode_utf8(d_val)
        if not path:
            raise Blocked("malformed assets.pb directory entry")
        directories.add(path)
    return directories


# ---- Signing verification & expected fingerprint pinning ----

def _jdk_tool(env, name):
    java_home = env.get("JAVA_HOME")
    if not java_home:
        raise Blocked("JAVA_HOME is not set")
    return str(Path(java_home) / "bin" / name)


def parse_manifest_digests(manifest_bytes):
    try:
        text = manifest_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise Blocked("invalid UTF-8 in META-INF/MANIFEST.MF") from None
    unfolded = re.sub(r"\r?\n ", "", text)
    sections = re.split(r"(?:\r?\n){2,}", unfolded.strip())
    digests = {}
    for section in sections[1:]:
        name = None
        strong = False
        for line in section.splitlines():
            if line.startswith("Name: "):
                name = line[6:]
            elif re.match(r"^SHA-(?:256|384|512)-Digest:\s+\S+", line, re.IGNORECASE):
                strong = True
        if name is not None:
            if name in digests:
                raise Blocked("duplicate entry in META-INF/MANIFEST.MF")
            digests[name] = strong
    return digests


def parse_keytool_signers(output):
    """Extract leaf certificate (fingerprint, is_debug) per Signer #N block."""
    if "not a signed jar file" in output.lower():
        raise Blocked("AAB is not a signed JAR")
    matches = list(re.finditer(r"^Signer #\d+:\s*$", output, re.MULTILINE))
    if not matches:
        raise Blocked("no signer certificates found in AAB")
    signers = []
    for idx, match in enumerate(matches):
        start = match.end()
        end = matches[idx + 1].start() if idx + 1 < len(matches) else len(output)
        block = output[start:end]
        # Exclude Timestamp Authority (TSA) and non-leaf chain certificates.
        for cutoff in (r"^\s*Timestamp:\s*$", r"^\s*>>>\s*TSA\b", r"^\s*Certificate\[2\]:\s*$"):
            cut = re.search(cutoff, block, re.MULTILINE)
            if cut:
                block = block[:cut.start()]
        fp_match = SHA256_LINE_RE.search(block)
        if not fp_match:
            raise Blocked("missing SHA-256 certificate fingerprint in keytool output")
        fp = normalize_fingerprint(fp_match.group(1))
        owner_issuer = "\n".join(
            line for line in block.splitlines()
            if re.match(r"^\s*(?:Owner|Issuer):", line, re.IGNORECASE)
        )
        signers.append((fp, bool(DEBUG_CERT_RE.search(owner_issuer))))
    return signers


def check_jarsigner_output(output, side):
    """Validate non-verbose jarsigner -verify output against actionable policy rules."""
    if not re.search(r"^\s*jar verified\.\s*$", output, re.MULTILINE):
        raise Blocked(f"{side} AAB failed jarsigner verification")
    for label, pattern in JARSIGNER_ACTIONABLE_WARNINGS:
        if pattern.search(output):
            raise Blocked(f"{side} AAB failed strict jarsigner policy ({label})")


def verify_aab_signing(aab, env, expected_fingerprint, side):
    try:
        with ZipFile(aab) as archive:
            names = archive.namelist()
            if len(names) != len(set(names)):
                raise Blocked(f"duplicate ZIP entries in {side} AAB")
            if "META-INF/MANIFEST.MF" not in names:
                raise Blocked(f"missing META-INF/MANIFEST.MF in {side} AAB")
            sf_stems, block_stems, payload_entries = set(), set(), []
            for name in names:
                if name == "META-INF/MANIFEST.MF" or name.endswith("/"):
                    continue
                sf = SIG_SF_RE.fullmatch(name)
                if sf:
                    sf_stems.add(sf.group(1).upper())
                    continue
                blk = SIG_BLOCK_RE.fullmatch(name)
                if blk:
                    block_stems.add(blk.group(1).upper())
                    continue
                payload_entries.append(name)
            if not sf_stems or not block_stems:
                raise Blocked(f"missing JAR signature entries in {side} AAB")
            if sf_stems != block_stems:
                raise Blocked(f"mismatched JAR signature block entries in {side} AAB")
            manifest_digests = parse_manifest_digests(archive.read("META-INF/MANIFEST.MF"))
            missing = [n for n in payload_entries if n not in manifest_digests]
            if missing:
                raise Blocked(f"unsigned manifest entries in {side} AAB (count={len(missing)})")
            weak = [n for n in payload_entries if not manifest_digests[n]]
            if weak:
                raise Blocked(f"weak or missing strong digest in {side} AAB manifest (count={len(weak)})")
    except BadZipFile:
        raise Blocked(f"invalid ZIP archive for {side} AAB") from None
    except OSError:
        raise Blocked(f"unreadable {side} AAB") from None

    # Omit -verbose so entry filenames never mix into jarsigner warning parsing.
    jarsigner = _jdk_tool(env, "jarsigner")
    verify_out = run(
        aab.parent,
        env,
        [jarsigner, "-J-Duser.language=en", "-J-Duser.country=US", "-verify", str(aab)],
        f"{side} jarsigner",
    ).decode("utf-8", "replace")
    check_jarsigner_output(verify_out, side)

    keytool = _jdk_tool(env, "keytool")
    cert_out = run(
        aab.parent,
        env,
        [keytool, "-J-Duser.language=en", "-J-Duser.country=US", "-printcert", "-jarfile", str(aab)],
        f"{side} keytool",
    ).decode("utf-8", "replace")
    signers = parse_keytool_signers(cert_out)
    if len(signers) != 1:
        raise Blocked(f"{side} AAB must have exactly one signer (found {len(signers)})")
    if len(sf_stems) != len(signers):
        raise Blocked(f"{side} AAB signature block count does not match signer count")
    fingerprint, is_debug = signers[0]
    if is_debug:
        raise Blocked(f"{side} AAB is signed with Android debug certificate")
    if not hmac.compare_digest(fingerprint, expected_fingerprint):
        raise Blocked(f"{side} AAB signing certificate fingerprint does not match expected")
    return fingerprint


# ---- DEX, payload, ABI & R8 evidence inspection ----

def _is_signature_entry(name):
    return (
        name == "META-INF/MANIFEST.MF"
        or bool(SIG_SF_RE.fullmatch(name))
        or bool(SIG_BLOCK_RE.fullmatch(name))
    )


def _validate_dex_bytes(data, side):
    if len(data) < 0x70 or not data.startswith(b"dex\n") or data[7:8] != b"\0":
        raise Blocked(f"invalid DEX header in {side} AAB")
    version = data[4:7]
    if not version.isdigit():
        raise Blocked(f"invalid DEX version in {side} AAB")
    file_size, header_size = struct.unpack_from("<II", data, 32)
    class_defs_size, = struct.unpack_from("<I", data, 96)
    if file_size != len(data) or header_size != 0x70 or class_defs_size == 0:
        raise Blocked(f"corrupted DEX structure in {side} AAB")
    return version.decode("ascii"), class_defs_size


def _payload_bucket(name):
    parts = name.split("/")
    if len(parts) >= 2:
        if parts[1] in ("res", "assets", "lib", "root"):
            return parts[1]
        if parts[1] in ("native.pb", "assets.pb"):
            return "pb"
    return "other"


def parse_r8_json(raw, side):
    try:
        data = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        raise Blocked(f"invalid r8.json in {side} AAB") from None
    if not isinstance(data, dict):
        raise Blocked(f"invalid r8.json in {side} AAB")
    version = data.get("version")
    if not isinstance(version, str) or not version.strip():
        raise Blocked(f"missing R8 version in {side} r8.json")
    options = data.get("options")
    if not isinstance(options, dict):
        raise Blocked(f"missing R8 options in {side} r8.json")
    if options.get("isDebugModeEnabled") is True:
        raise Blocked(f"{side} r8.json reports debug mode enabled")
    if options.get("isShrinkingEnabled") is not True:
        raise Blocked(f"{side} r8.json does not confirm shrinking enabled")
    return {
        "version": version.strip(),
        "min_api": options.get("minApiLevel"),
        "shrinking": options.get("isShrinkingEnabled"),
        "obfuscation": options.get("isObfuscationEnabled"),
        "optimization": options.get("isOptimizationEnabled"),
        "access_modification": options.get("isAccessModificationEnabled"),
        "proguard_compat": options.get("isProGuardCompatibilityModeEnabled"),
    }


def parse_proguard_map(raw, side):
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise Blocked(f"invalid UTF-8 in {side} proguard.map") from None
    classes, compose, in_compose = set(), Counter(), False
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        if not line.startswith(" ") and " -> " in line and line.rstrip().endswith(":"):
            original = line.split(" -> ", 1)[0].strip()
            if original:
                classes.add(original)
            in_compose = line.strip() == "ComposeStackTrace -> $$compose:"
        elif in_compose and line.startswith(" ") and " -> " in line:
            compose[line.strip()] += 1
    if not classes:
        raise Blocked(f"empty or invalid R8 proguard.map in {side} AAB")
    return classes, compose


def parse_r8_configuration(path, side):
    if not path.is_file():
        raise Blocked(f"missing R8 configuration.txt for {side}")
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        raise Blocked(f"unreadable R8 configuration.txt for {side}") from None
    non_empty = [line.split("#", 1)[0].strip() for line in text.splitlines()]
    non_empty = [line for line in non_empty if line]
    if not non_empty:
        raise Blocked(f"empty R8 configuration.txt for {side}")
    chunks = re.split(r"\n(?=-)", "\n".join(non_empty))
    rules = Counter(" ".join(chunk.split()) for chunk in chunks if chunk.strip())
    if not rules:
        raise Blocked(f"empty R8 configuration.txt for {side}")
    return rules


def parse_r8_seeds(path, side):
    try:
        lines = [line.strip() for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    except (OSError, UnicodeDecodeError):
        raise Blocked(f"unreadable R8 seeds.txt for {side}") from None
    if not lines:
        raise Blocked(f"empty R8 seeds.txt for {side}")
    return Counter(lines)


def _locate_r8_reports(report_dir, side):
    base = Path(report_dir)
    if not base.is_dir():
        raise Blocked(f"missing {side} R8 report directory")
    mapping = base / "mapping.txt"
    config = base / "r8/configuration.txt" if (base / "r8/configuration.txt").is_file() else base / "configuration.txt"
    seeds = base / "r8/seeds.txt" if (base / "r8/seeds.txt").is_file() else base / "seeds.txt"
    if not mapping.is_file():
        raise Blocked(f"missing R8 mapping.txt for {side}")
    if not config.is_file():
        raise Blocked(f"missing R8 configuration.txt for {side}")
    return mapping, config, (seeds if seeds.is_file() else None)


def inspect_aab(aab, side):
    try:
        with ZipFile(aab) as archive:
            names = archive.namelist()
            if len(names) != len(set(names)):
                raise Blocked(f"duplicate ZIP entries in {side} AAB")
            file_names = [n for n in names if not n.endswith("/")]
            name_set = set(file_names)

            for required in ("BundleConfig.pb", "base/manifest/AndroidManifest.xml", "base/resources.pb"):
                if required not in name_set:
                    raise Blocked(f"missing {required} in {side} AAB")

            modules = sorted(
                {n.split("/")[0] for n in file_names} - {"META-INF", "BUNDLE-METADATA", "BundleConfig.pb"}
            )
            if "base" not in modules:
                raise Blocked(f"missing base module in {side} AAB")

            bundle_config = parse_bundle_config(archive.read("BundleConfig.pb"))
            identity = parse_manifest_identity(archive.read("base/manifest/AndroidManifest.xml"))

            manifests = {"base": identity["tree"]}
            resource_packages = {"base": parse_resources_package_ids(archive.read("base/resources.pb"))}
            for mod in modules:
                if mod == "base":
                    continue
                m_entry = f"{mod}/manifest/AndroidManifest.xml"
                if m_entry not in name_set:
                    raise Blocked(f"missing module manifest in {side} AAB")
                manifests[mod] = parse_xml_root(archive.read(m_entry))
                r_entry = f"{mod}/resources.pb"
                if r_entry in name_set:
                    resource_packages[mod] = parse_resources_package_ids(archive.read(r_entry))

            dex_versions, dex_counts, dex_classes_total = set(), Counter(), 0
            for name in file_names:
                parts = name.split("/")
                if len(parts) >= 2 and parts[0] in modules and parts[1] == "dex":
                    m = MODULE_DEX_RE.fullmatch(name)
                    if not m:
                        raise Blocked(f"unexpected DEX entry layout in {side} AAB")
                    ver, class_count = _validate_dex_bytes(archive.read(name), side)
                    dex_versions.add(ver)
                    dex_counts[m.group(1)] += 1
                    dex_classes_total += class_count
            if "base/dex/classes.dex" not in name_set or dex_counts["base"] < 1:
                raise Blocked(f"missing base DEX in {side} AAB")
            if len(dex_versions) != 1:
                raise Blocked(f"inconsistent DEX versions in {side} AAB")

            native_hashes, abis, native_pb_by_mod, assets_pb_by_mod = {}, set(), {}, {}
            for mod in modules:
                mod_native_dirs = {}
                for n in (e for e in file_names if e.startswith(f"{mod}/lib/")):
                    m = MODULE_LIB_RE.fullmatch(n)
                    if not m:
                        raise Blocked(f"malformed native library path in {side} AAB")
                    abi = m.group(2)
                    if abi not in KNOWN_ABIS:
                        raise Blocked(f"unknown ABI in {side} AAB")
                    abis.add(abi)
                    mod_native_dirs[f"lib/{abi}"] = abi
                    native_hashes[n] = hashlib.sha256(archive.read(n)).hexdigest()
                native_pb_entry = f"{mod}/native.pb"
                if mod_native_dirs:
                    if native_pb_entry not in name_set:
                        raise Blocked(f"missing native.pb for native libraries in {side} AAB")
                    declared = parse_native_pb(archive.read(native_pb_entry))
                    if declared != mod_native_dirs:
                        raise Blocked(f"native.pb does not match lib/ ABIs in {side} AAB")
                    native_pb_by_mod[mod] = declared
                elif native_pb_entry in name_set:
                    declared = parse_native_pb(archive.read(native_pb_entry))
                    if declared:
                        raise Blocked(f"native.pb declares ABIs without lib/ entries in {side} AAB")
                    native_pb_by_mod[mod] = declared

                mod_asset_dirs = {
                    n[len(mod) + 1:].rsplit("/", 1)[0]
                    for n in file_names
                    if n.startswith(f"{mod}/assets/")
                }
                assets_pb_entry = f"{mod}/assets.pb"
                if mod_asset_dirs:
                    if assets_pb_entry not in name_set:
                        raise Blocked(f"missing assets.pb for assets in {side} AAB")
                    declared_assets = parse_assets_pb(archive.read(assets_pb_entry))
                    if declared_assets != mod_asset_dirs:
                        raise Blocked(f"assets.pb does not match assets/ directories in {side} AAB")
                    assets_pb_by_mod[mod] = declared_assets
                elif assets_pb_entry in name_set:
                    declared_assets = parse_assets_pb(archive.read(assets_pb_entry))
                    if declared_assets:
                        raise Blocked(f"assets.pb declares directories without assets/ entries in {side} AAB")
                    assets_pb_by_mod[mod] = declared_assets

            if D8_METADATA_ENTRY in name_set:
                raise Blocked(f"{side} AAB contains d8.json instead of r8.json")
            if R8_METADATA_ENTRY not in name_set:
                raise Blocked(f"missing R8 metadata (r8.json) in {side} AAB")
            r8_meta = parse_r8_json(archive.read(R8_METADATA_ENTRY), side)

            if PROGUARD_MAP_ENTRY not in name_set:
                raise Blocked(f"missing R8 proguard.map in {side} AAB")
            proguard_map_bytes = archive.read(PROGUARD_MAP_ENTRY)
            r8_classes, compose_map = parse_proguard_map(proguard_map_bytes, side)

            has_profile = PROFILE_ENTRY in name_set
            if has_profile != (PROFILE_META_ENTRY in name_set):
                raise Blocked(f"incomplete baseline profile metadata in {side} AAB")
            if has_profile:
                if not archive.read(PROFILE_ENTRY).startswith(b"pro\0") or not archive.read(PROFILE_META_ENTRY).startswith(b"prm\0"):
                    raise Blocked(f"invalid baseline profile header in {side} AAB")

            has_app_metadata = APP_METADATA_ENTRY in name_set
            if has_app_metadata and not archive.read(APP_METADATA_ENTRY).strip():
                raise Blocked(f"empty app-metadata.properties in {side} AAB")

            debug_symbols = {
                n: hashlib.sha256(archive.read(n)).hexdigest()
                for n in file_names
                if n.startswith(DEBUG_SYMBOLS_PREFIX)
            }

            payload_entries = {}
            for name in file_names:
                if (
                    _is_signature_entry(name)
                    or name == "BundleConfig.pb"
                    or name.startswith("BUNDLE-METADATA/")
                    or MODULE_DEX_RE.fullmatch(name)
                ):
                    continue
                parts = name.split("/")
                if len(parts) >= 2 and parts[0] in modules:
                    if name == f"{parts[0]}/manifest/AndroidManifest.xml" or name == f"{parts[0]}/resources.pb":
                        continue
                payload_entries[name] = archive.read(name)

            return {
                "modules": tuple(modules),
                "bundle_config": bundle_config,
                "identity": identity,
                "manifests": manifests,
                "resource_packages": resource_packages,
                "dex_version": next(iter(dex_versions)),
                "dex_files": sum(dex_counts.values()),
                "dex_class_defs": dex_classes_total,
                "abis": frozenset(abis),
                "native_hashes": native_hashes,
                "native_pb": native_pb_by_mod,
                "assets_pb": assets_pb_by_mod,
                "payload_entries": payload_entries,
                "r8_meta": r8_meta,
                "proguard_map_bytes": proguard_map_bytes,
                "r8_classes": r8_classes,
                "compose_map": compose_map,
                "has_profile": has_profile,
                "has_app_metadata": has_app_metadata,
                "debug_symbols": debug_symbols,
            }
    except BadZipFile:
        raise Blocked(f"invalid ZIP archive for {side} AAB") from None
    except OSError:
        raise Blocked(f"unreadable {side} AAB") from None


def _compare_counter(ref_counter, cand_counter):
    return sum((ref_counter - cand_counter).values()), sum((cand_counter - ref_counter).values())


def _try_parse_proto_xml(data):
    try:
        return parse_xml_root(data)
    except Blocked:
        return None


def qualify(
    reference_aab,
    candidate_aab,
    *,
    expected_cert_sha256=None,
    expected_cert_sha256_file=None,
    reference_r8=None,
    candidate_r8=None,
    expected_package=None,
    expected_version_code=None,
    expected_version_name=None,
    expected_abis=None,
    env=None,
):
    """Run strict fail-closed static qualification of candidate AAB against reference AAB."""
    expected_fp = load_expected_fingerprint(expected_cert_sha256, expected_cert_sha256_file)
    expected_abi_set = normalize_expected_abis(expected_abis)
    validate_expected_identity(expected_package, expected_version_code, expected_version_name)

    ref_path, cand_path = Path(reference_aab), Path(candidate_aab)
    if not ref_path.is_file():
        raise Blocked("missing reference AAB")
    if not cand_path.is_file():
        raise Blocked("missing candidate AAB")
    if reference_r8 is None:
        raise Blocked("missing reference R8 report directory")
    if candidate_r8 is None:
        raise Blocked("missing candidate R8 report directory")

    run_env = dict(os.environ if env is None else env)

    # 1. Signing verification & expected fingerprint pinning
    ref_fp = verify_aab_signing(ref_path, run_env, expected_fp, "reference")
    cand_fp = verify_aab_signing(cand_path, run_env, expected_fp, "candidate")
    if not hmac.compare_digest(ref_fp, cand_fp):
        raise Blocked("AAB signing certificate mismatch between reference and candidate")

    # 2. Inspect both AABs
    ref = inspect_aab(ref_path, "reference")
    cand = inspect_aab(cand_path, "candidate")

    # 3. Identity & manifest checks
    id_diffs = [
        field
        for field in ("package", "version_code", "version_name", "min_sdk", "target_sdk", "launchers")
        if ref["identity"][field] != cand["identity"][field]
    ]
    if id_diffs:
        raise Blocked(f"AAB identity differs ({', '.join(id_diffs)})")
    if expected_package is not None and ref["identity"]["package"] != expected_package:
        raise Blocked("AAB package does not match expected package")
    if expected_version_code is not None and ref["identity"]["version_code"] != expected_version_code:
        raise Blocked("AAB versionCode does not match expected versionCode")
    if expected_version_name is not None and ref["identity"]["version_name"] != expected_version_name:
        raise Blocked("AAB versionName does not match expected versionName")

    if ref["modules"] != cand["modules"]:
        raise Blocked(f"AAB module inventory differs (gradle={len(ref['modules'])} kiln={len(cand['modules'])})")
    if ref["manifests"] != cand["manifests"]:
        raise Blocked("AAB decoded manifest differs")
    if ref["resource_packages"] != cand["resource_packages"]:
        raise Blocked("AAB resource package table differs")
    if ref["bundle_config"] != cand["bundle_config"]:
        raise Blocked("AAB BundleConfig.pb semantics differ")
    if ref["dex_version"] != cand["dex_version"]:
        raise Blocked("AAB DEX version differs")

    # 4. ABI & native library checks
    if ref["abis"] != cand["abis"]:
        raise Blocked(
            f"AAB ABIs differ (only_gradle={sorted(ref['abis'] - cand['abis'])} "
            f"only_kiln={sorted(cand['abis'] - ref['abis'])})"
        )
    if expected_abi_set is not None and ref["abis"] != expected_abi_set:
        raise Blocked(
            f"AAB ABIs do not match expected (missing={sorted(expected_abi_set - ref['abis'])} "
            f"extra={sorted(ref['abis'] - expected_abi_set)})"
        )
    if ref["native_pb"] != cand["native_pb"]:
        raise Blocked("AAB native.pb metadata differs")
    if ref["native_hashes"].keys() != cand["native_hashes"].keys():
        raise Blocked(
            f"AAB native library inventory differs ("
            f"only_gradle={len(ref['native_hashes'].keys() - cand['native_hashes'].keys())} "
            f"only_kiln={len(cand['native_hashes'].keys() - ref['native_hashes'].keys())})"
        )
    native_diffs = sum(1 for k, v in ref["native_hashes"].items() if cand["native_hashes"][k] != v)
    if native_diffs:
        raise Blocked(f"AAB native library payload differs (count={native_diffs})")

    # 5. Non-DEX release payload & metadata checks
    if ref["assets_pb"] != cand["assets_pb"]:
        raise Blocked("AAB assets.pb metadata differs")
    only_ref_entries = ref["payload_entries"].keys() - cand["payload_entries"].keys()
    only_cand_entries = cand["payload_entries"].keys() - ref["payload_entries"].keys()
    if only_ref_entries or only_cand_entries:
        raise Blocked(
            f"AAB payload inventory differs ("
            f"only_gradle={dict(Counter(_payload_bucket(n) for n in only_ref_entries))} "
            f"only_kiln={dict(Counter(_payload_bucket(n) for n in only_cand_entries))})"
        )
    payload_diffs = Counter()
    for name, left in ref["payload_entries"].items():
        if name.endswith(("/native.pb", "/assets.pb")):
            continue
        right = cand["payload_entries"][name]
        if left == right:
            continue
        parts = name.split("/")
        if len(parts) >= 2 and parts[1] == "res":
            xml_left = _try_parse_proto_xml(left)
            if xml_left is not None and xml_left == _try_parse_proto_xml(right):
                continue
        payload_diffs[_payload_bucket(name)] += 1
    if payload_diffs:
        raise Blocked(f"AAB payload differs ({dict(payload_diffs)})")

    if ref["has_profile"] != cand["has_profile"]:
        raise Blocked("AAB baseline profile presence differs")
    if ref["has_app_metadata"] != cand["has_app_metadata"]:
        raise Blocked("AAB app-metadata.properties presence differs")
    if ref["debug_symbols"].keys() != cand["debug_symbols"].keys():
        raise Blocked(
            f"AAB native debug symbols inventory differs ("
            f"only_gradle={len(ref['debug_symbols'].keys() - cand['debug_symbols'].keys())} "
            f"only_kiln={len(cand['debug_symbols'].keys() - ref['debug_symbols'].keys())})"
        )
    sym_diffs = sum(1 for k, v in ref["debug_symbols"].items() if cand["debug_symbols"][k] != v)
    if sym_diffs:
        raise Blocked(f"AAB native debug symbols payload differs (count={sym_diffs})")

    # 6. R8 shrinking & obfuscation evidence
    if ref["r8_meta"] != cand["r8_meta"]:
        changed = [k for k in ref["r8_meta"] if ref["r8_meta"][k] != cand["r8_meta"][k]]
        raise Blocked(f"R8 build metadata differs ({', '.join(changed)})")

    ref_map_path, ref_cfg_path, ref_seeds_path = _locate_r8_reports(reference_r8, "reference")
    cand_map_path, cand_cfg_path, cand_seeds_path = _locate_r8_reports(candidate_r8, "candidate")

    if ref_map_path.read_bytes() != ref["proguard_map_bytes"]:
        raise Blocked("reference R8 mapping.txt does not match AAB proguard.map")
    if cand_map_path.read_bytes() != cand["proguard_map_bytes"]:
        raise Blocked("candidate R8 mapping.txt does not match AAB proguard.map")

    ref_rules = parse_r8_configuration(ref_cfg_path, "reference")
    cand_rules = parse_r8_configuration(cand_cfg_path, "candidate")
    if ref_rules != cand_rules:
        only_ref, only_cand = _compare_counter(ref_rules, cand_rules)
        raise Blocked(f"R8 configuration rules differ (only_gradle={only_ref} only_kiln={only_cand})")

    if (ref_seeds_path is None) != (cand_seeds_path is None):
        raise Blocked("R8 seeds.txt presence differs")
    seeds_count = 0
    if ref_seeds_path is not None:
        ref_seeds = parse_r8_seeds(ref_seeds_path, "reference")
        cand_seeds = parse_r8_seeds(cand_seeds_path, "candidate")
        if ref_seeds != cand_seeds:
            only_ref, only_cand = _compare_counter(ref_seeds, cand_seeds)
            raise Blocked(f"R8 seeds differ (only_gradle={only_ref} only_kiln={only_cand})")
        seeds_count = sum(ref_seeds.values())

    if ref["compose_map"] != cand["compose_map"]:
        only_ref, only_cand = _compare_counter(ref["compose_map"], cand["compose_map"])
        raise Blocked(f"R8 Compose stack trace entries differ (only_gradle={only_ref} only_kiln={only_cand})")

    only_ref_cls = ref["r8_classes"] - cand["r8_classes"]
    only_cand_cls = cand["r8_classes"] - ref["r8_classes"]
    if only_ref_cls or only_cand_cls:
        raise Blocked(f"R8 mapping classes differ (only_gradle={len(only_ref_cls)} only_kiln={len(only_cand_cls)})")

    return {
        "ok": True,
        "scope": "static-aab-qualification",
        "checks": {
            "identity_matched": True,
            "signing_verified_and_pinned": True,
            "debug_cert_rejected": True,
            "debuggable_false": True,
            "modules": len(ref["modules"]),
            "abis": sorted(ref["abis"]),
            "native_libraries": len(ref["native_hashes"]),
            "payload_entries": len(ref["payload_entries"]),
            "dex_version": ref["dex_version"],
            "gradle_dex_files": ref["dex_files"],
            "kiln_dex_files": cand["dex_files"],
            "r8_rules": sum(ref_rules.values()),
            "r8_mapped_classes": len(ref["r8_classes"]),
            "r8_compose_entries": sum(ref["compose_map"].values()),
            "r8_seeds": seeds_count,
            "baseline_profile_present": ref["has_profile"],
            "debug_symbols": len(ref["debug_symbols"]),
        },
        "unverified_limits": list(UNVERIFIED_RUNTIME_LIMITS),
    }


def sanitized_env(work, base_env=None):
    source_env = os.environ if base_env is None else base_env
    env = {
        k: source_env[k]
        for k in ("HOME", "PATH", "JAVA_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT", "LANG", "TMPDIR")
        if k in source_env
    }
    if "ANDROID_HOME" not in env and "ANDROID_SDK_ROOT" in env:
        env["ANDROID_HOME"] = env["ANDROID_SDK_ROOT"]
    if "JAVA_HOME" in env:
        java_bin = str(Path(env["JAVA_HOME"]) / "bin")
        path_entries = env.get("PATH", "").split(os.pathsep) if env.get("PATH") else []
        if path_entries[:1] != [java_bin]:
            env["PATH"] = os.pathsep.join([java_bin, *path_entries]) if path_entries else java_bin
    android_home = work / "android-home"
    android_home.mkdir(parents=True, exist_ok=True)
    env.update(
        KILN_STRICT_IMPORT="1",
        KILN_STORE=str(work / "store"),
        KILN_CACHE="off",
        ANDROID_USER_HOME=str(android_home),
        GRADLE_USER_HOME=str(work / "gradle-home"),
        GRADLE_OPTS="-Dorg.gradle.daemon=false",
    )
    return env


def gate(
    source,
    work,
    *,
    expected_cert_sha256=None,
    expected_cert_sha256_file=None,
    variant="release",
    services=None,
    expected_package=None,
    expected_version_code=None,
    expected_version_name=None,
    expected_abis=None,
):
    if not variant or "debug" in variant.lower():
        raise Blocked("release qualification requires a non-debug variant")
    expected_fp = load_expected_fingerprint(expected_cert_sha256, expected_cert_sha256_file)
    expected_abi_set = normalize_expected_abis(expected_abis)
    validate_expected_identity(expected_package, expected_version_code, expected_version_name)

    env = sanitized_env(work)
    project, reference = work / "project", work / "reference"
    checkout(Path(source), project, env, Path(services) if services is not None else None)
    shutil.copytree(project, reference, symlinks=True)

    kiln(project, env, "import", variant, "--android-only")
    lock_file = project / "kiln.lock"
    if (
        not (project / "kiln.xdl").is_file()
        or not lock_file.is_file()
        or not (project / ".kiln/gradle.json").is_file()
        or (project / ".kiln/import-pending").exists()
    ):
        raise Blocked("import: missing generated files or pending import marker")
    lock_bytes = lock_file.read_bytes()
    if b"[import scope]\nandroid\n" not in lock_bytes:
        raise Blocked("import: missing android-only scope in kiln.lock")

    kiln(project, env, "check", variant, "--android-only", "--offline", "--model", ".kiln/gradle.json")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("check: kiln.lock changed")

    gradle_task = f":androidApp:bundle{variant[0].upper()}{variant[1:]}"
    run(reference, env, ["./gradlew", "--no-daemon", "--no-scan", gradle_task], "Gradle bundle")
    aabs = sorted((reference / "androidApp/build/outputs/bundle" / variant).glob("*.aab"))
    if len(aabs) != 1:
        raise Blocked(f"expected one Gradle release AAB (found {len(aabs)})")

    report = kiln(project, env, "build", variant, ":androidApp", "--bundle", "--once", "--locked")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("build: kiln.lock changed")
    bundle_rel = report.get("bundle")
    if report.get("signed") is not True or not isinstance(bundle_rel, str):
        raise Blocked("invalid Kiln AAB output")
    try:
        candidate_aab = (project / bundle_rel).resolve(strict=True)
    except OSError:
        raise Blocked("invalid Kiln AAB output") from None
    if not candidate_aab.is_file() or not candidate_aab.is_relative_to(project.resolve()):
        raise Blocked("invalid Kiln AAB output")

    return qualify(
        aabs[0],
        candidate_aab,
        expected_cert_sha256=expected_fp,
        reference_r8=reference / "androidApp/build/outputs/mapping" / variant,
        candidate_r8=candidate_aab.parent,
        expected_package=expected_package,
        expected_version_code=expected_version_code,
        expected_version_name=expected_version_name,
        expected_abis=expected_abi_set,
        env=env,
    )


def _add_qualification_args(parser):
    fp_group = parser.add_mutually_exclusive_group(required=True)
    fp_group.add_argument(
        "--expected-cert-sha256",
        help="Expected release signing certificate SHA-256 fingerprint (64 hex chars or colon-separated).",
    )
    fp_group.add_argument(
        "--expected-cert-sha256-file",
        type=Path,
        help="File containing the single expected release signing certificate SHA-256 fingerprint.",
    )
    parser.add_argument("--expected-package", help="Optional expected Android release applicationId.")
    parser.add_argument("--expected-version-code", type=int, help="Optional expected Android versionCode.")
    parser.add_argument("--expected-version-name", help="Optional expected Android versionName.")
    parser.add_argument(
        "--expected-abis",
        help="Optional comma-separated exact list of expected ABIs (e.g. arm64-v8a,armeabi-v7a).",
    )
    parser.add_argument("--json", action="store_true", help="Emit structured JSON report.")


def _format_human_summary(result):
    checks = result["checks"]
    lines = [
        "Strict release AAB static qualification passed",
        (
            f"Verified: identity=ok signing=pinned-non-debug modules={checks['modules']} "
            f"abis={','.join(checks['abis']) or 'none'} native_libs={checks['native_libraries']} "
            f"payload={checks['payload_entries']} dex_ver={checks['dex_version']} "
            f"dex_files=(gradle={checks['gradle_dex_files']},kiln={checks['kiln_dex_files']}) "
            f"r8_rules={checks['r8_rules']} r8_classes={checks['r8_mapped_classes']} "
            f"r8_compose={checks['r8_compose_entries']} r8_seeds={checks['r8_seeds']}"
        ),
        "Unverified runtime limits:",
    ]
    lines.extend(f"- {limit}" for limit in result["unverified_limits"])
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    cmp_parser = subparsers.add_parser(
        "compare",
        help="Qualify a pre-built Kiln release AAB against a Gradle reference release AAB.",
    )
    cmp_parser.add_argument("--reference", type=Path, required=True, help="Gradle reference release .aab")
    cmp_parser.add_argument("--candidate", type=Path, required=True, help="Kiln candidate release .aab")
    cmp_parser.add_argument(
        "--reference-r8",
        type=Path,
        required=True,
        help="Gradle R8 mapping directory (mapping.txt, configuration.txt, optional seeds.txt).",
    )
    cmp_parser.add_argument(
        "--candidate-r8",
        type=Path,
        required=True,
        help="Kiln release app output directory (mapping.txt, r8/configuration.txt, optional r8/seeds.txt).",
    )
    _add_qualification_args(cmp_parser)

    gate_parser = subparsers.add_parser(
        "gate",
        help="Clone committed HEAD, run strict Android-only release import/check/build, and qualify the AAB.",
    )
    gate_parser.add_argument("source", type=Path, help="Trusted local Git checkout.")
    gate_parser.add_argument("--services", type=Path, help="Optional trusted local google-services.json.")
    gate_parser.add_argument("--variant", default="release", help="Release variant name (default: release).")
    _add_qualification_args(gate_parser)

    args = parser.parse_args(argv)
    try:
        if args.command == "compare":
            result = qualify(
                args.reference.resolve(),
                args.candidate.resolve(),
                expected_cert_sha256=args.expected_cert_sha256,
                expected_cert_sha256_file=(
                    args.expected_cert_sha256_file.resolve() if args.expected_cert_sha256_file else None
                ),
                reference_r8=args.reference_r8.resolve(),
                candidate_r8=args.candidate_r8.resolve(),
                expected_package=args.expected_package,
                expected_version_code=args.expected_version_code,
                expected_version_name=args.expected_version_name,
                expected_abis=args.expected_abis,
            )
        else:
            services = args.services.resolve() if args.services else None
            with tempfile.TemporaryDirectory() as tmp:
                result = gate(
                    args.source.resolve(),
                    Path(tmp).resolve(),
                    expected_cert_sha256=args.expected_cert_sha256,
                    expected_cert_sha256_file=(
                        args.expected_cert_sha256_file.resolve() if args.expected_cert_sha256_file else None
                    ),
                    variant=args.variant,
                    services=services,
                    expected_package=args.expected_package,
                    expected_version_code=args.expected_version_code,
                    expected_version_name=args.expected_version_name,
                    expected_abis=args.expected_abis,
                )
    except Blocked as exc:
        if args.json:
            print(json.dumps({
                "ok": False,
                "scope": "static-aab-qualification",
                "error": str(exc),
                "unverified_limits": list(UNVERIFIED_RUNTIME_LIMITS),
            }))
            sys.exit(1)
        sys.exit(f"Blocked: {exc}")
    except Exception as exc:
        if args.json:
            print(json.dumps({
                "ok": False,
                "scope": "static-aab-qualification",
                "error": f"Release qualification failed ({type(exc).__name__})",
                "unverified_limits": list(UNVERIFIED_RUNTIME_LIMITS),
            }))
            sys.exit(1)
        sys.exit(f"Release qualification failed ({type(exc).__name__})")

    if args.json:
        print(json.dumps(result))
    else:
        print(_format_human_summary(result))


if __name__ == "__main__":
    main()
