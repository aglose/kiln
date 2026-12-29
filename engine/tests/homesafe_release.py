"""Strict private Android release AAB qualification gate.

Qualifies a Tandoor-built release Android App Bundle (.aab) against a Gradle
reference release AAB using fail-closed static checks:
- Release identity (package, versionCode, versionName, SDK levels, non-debug
  package and manifest, launchable activities, normalized manifest XML,
  resources.pb package IDs and normalized resource tables, and BundleConfig.pb
  semantics).
- JAR signing verification via jarsigner, complete MANIFEST.MF strong-digest
  coverage, leaf signing certificate SHA-256 pinning via keytool against an
  explicit expected fingerprint, and rejection of Android debug certificates.
- Release payload, ZIP compression parity, DEX header/version/class integrity
  (including manifest component survival), deobfuscated META-INF/services
  parity, baseline profile DEX binding, dependencies.pb digest-bearing library
  parity, native.pb/assets.pb consistency, ABI inventory, and byte-for-byte
  native .so parity.
- R8 shrinking/obfuscation evidence: embedded r8.json (including optimization,
  resource shrinking, startup/DEX layout optimization, and DEX checksum
  binding), embedded proguard.map (including Compose stack trace entries, kept
  unobfuscated classes, and full class-set parity with redacted breakdown), and
  external R8 report directories (binding mapping.txt to proguard.map,
  normalized configuration.txt rules, and seeds.txt when present).

Failure messages report only fixed labels, standard ABI names, and counts so
private paths, package names, class names, and credentials never reach logs.

Unverified runtime limits:
- Static structural, signing, ABI, and R8 parity does not prove bytecode or
  runtime execution equivalence.
- Optional local bundletool checks cover only selected device specs.
  Play Store APK splitting, Play App Signing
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
import zlib

from homesafe import Blocked, checkout, tandoor, run

ANDROID_NS = "http://schemas.android.com/apk/res/android"
MAIN_ACTION = "android.intent.action.MAIN"
LAUNCHER_CATEGORY = "android.intent.category.LAUNCHER"

PACKAGE_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+$")
HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")
COLON_HEX64_RE = re.compile(r"^[0-9a-fA-F]{2}(?::[0-9a-fA-F]{2}){31}$")
MODULE_DEX_RE = re.compile(r"^([^/]+)/dex/classes(?:[2-9]|[1-9][0-9]+)?\.dex$")
MODULE_LIB_RE = re.compile(r"^([^/]+)/lib/([^/]+)/[^/]+\.so$")
MODULE_SERVICE_RE = re.compile(r"^([^/]+)/root/META-INF/services/([^/]+)$")
SIG_SF_RE = re.compile(r"^META-INF/([^/]+)\.SF$", re.IGNORECASE)
SIG_BLOCK_RE = re.compile(r"^META-INF/([^/]+)\.(?:RSA|DSA|EC)$", re.IGNORECASE)
DEBUG_CERT_RE = re.compile(r"\bCN\s*=\s*[^,\n]*?\bDebug\b", re.IGNORECASE)
SHA256_LINE_RE = re.compile(
    r"^\s*SHA-?256\s*:\s*([0-9a-fA-F]{2}(?::[0-9a-fA-F]{2}){31}|[0-9a-fA-F]{64})\s*$",
    re.MULTILINE,
)

FRAMEWORK_COMPONENT_PREFIXES = ("android.", "com.android.internal.")
STANDARD_RESOURCE_TYPES = frozenset({
    "anim", "animator", "array", "attr", "^attr-private", "bool", "color",
    "dimen", "drawable", "font", "fraction", "id", "integer", "interpolator",
    "layout", "menu", "mipmap", "navigation", "plurals", "raw", "string",
    "style", "styleable", "transition", "xml",
})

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
DEPENDENCIES_ENTRY = "BUNDLE-METADATA/com.android.tools.build.libraries/dependencies.pb"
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

COMMON_RUNTIME_LIMITS = (
    "Physical-device launch, UI flows, release crash symbolication, push delivery, and backend/Firebase integrations are not verified.",
    "Production key custody and store publishing remain outside this gate; passing this check does not authorize autonomous release publication.",
)

UNVERIFIED_RUNTIME_LIMITS = (
    "Bytecode and runtime execution equivalence are not verified (static AAB structural, signing, ABI, and R8 evidence only).",
    "Play Store APK splitting (bundletool/Play delivery), Play App Signing re-signing, and device installation are not verified.",
    *COMMON_RUNTIME_LIMITS,
)

SPLIT_RUNTIME_LIMITS = (
    "Bytecode and runtime execution equivalence are not verified.",
    "Local split checks cover only the selected device specs. Play Store delivery, Play App Signing "
    "re-signing, and device installation are not verified.",
    *COMMON_RUNTIME_LIMITS,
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
    components = {
        "application": set(),
        "activity": set(),
        "service": set(),
        "receiver": set(),
        "provider": set(),
        "activity_alias_target": set(),
    }
    app_name = _attr_str(app_attrs, ANDROID_NS, "name")
    if app_name:
        resolved = _resolve_component(package, app_name)
        if not resolved.startswith(FRAMEWORK_COMPONENT_PREFIXES):
            components["application"].add(resolved)

    for tag in ("activity", "service", "receiver", "provider"):
        for comp in _child_elements(app, tag):
            comp_name = _attr_str(_attr_map(comp), ANDROID_NS, "name")
            if comp_name:
                resolved = _resolve_component(package, comp_name)
                if not resolved.startswith(FRAMEWORK_COMPONENT_PREFIXES):
                    components[tag].add(resolved)

    for comp in _child_elements(app, "activity-alias"):
        target_name = _attr_str(_attr_map(comp), ANDROID_NS, "targetActivity")
        if target_name:
            resolved = _resolve_component(package, target_name)
            if not resolved.startswith(FRAMEWORK_COMPONENT_PREFIXES):
                components["activity_alias_target"].add(resolved)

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
        "components": {tag: tuple(sorted(names)) for tag, names in components.items()},
        "tree": root,
    }


def _norm_res_ref(data):
    # Strip aapt2 compile-time Reference fields 6 (type_flags) and 7 (allow_raw).
    return tuple((f, w, v) for f, w, v in _proto_fields(data) if f not in (6, 7))


def _norm_res_item(data):
    out = []
    for f, w, v in _proto_fields(data):
        if f == 1 and w == 2:
            out.append((f, w, _norm_res_ref(v)))
        else:
            out.append((f, w, v))
    return tuple(out)


def _norm_res_compound_entry(data, ref_fields, item_fields):
    out = []
    for f, w, v in _proto_fields(data):
        if f in (1, 2):  # Source, comment
            continue
        if f in ref_fields and w == 2:
            out.append((f, w, _norm_res_ref(v)))
        elif f in item_fields and w == 2:
            out.append((f, w, _norm_res_item(v)))
        else:
            out.append((f, w, v))
    return tuple(out)


def _norm_res_compound(data):
    out = []
    for f, w, v in _proto_fields(data):
        if w != 2:
            out.append((f, w, v))
            continue
        if f == 1:  # Attribute: 4=repeated Symbol (emitted in map order by aapt2)
            a_fields, syms = [], []
            for af, aw, av in _proto_fields(v):
                if af == 4 and aw == 2:
                    syms.append(_norm_res_compound_entry(av, {3}, set()))
                else:
                    a_fields.append((af, aw, av))
            syms.sort()
            out.append((f, w, (tuple(a_fields), tuple(syms))))
        elif f == 2:  # Style: 1=parent(Ref), 2=parent_source, 3=repeated Entry
            s_fields = []
            for sf, sw, sv in _proto_fields(v):
                if sf == 2:
                    continue
                if sf == 1 and sw == 2:
                    s_fields.append((sf, sw, _norm_res_ref(sv)))
                elif sf == 3 and sw == 2:
                    s_fields.append((sf, sw, _norm_res_compound_entry(sv, {3}, {4})))
                else:
                    s_fields.append((sf, sw, sv))
            out.append((f, w, tuple(s_fields)))
        elif f == 3:  # Styleable: 1=repeated Entry (3=attr Ref)
            items = [
                (sf, sw, _norm_res_compound_entry(sv, {3}, set())) if sf == 1 and sw == 2 else (sf, sw, sv)
                for sf, sw, sv in _proto_fields(v)
            ]
            out.append((f, w, tuple(items)))
        elif f == 4:  # Array: 1=repeated Element (3=item Item)
            items = [
                (sf, sw, _norm_res_compound_entry(sv, set(), {3})) if sf == 1 and sw == 2 else (sf, sw, sv)
                for sf, sw, sv in _proto_fields(v)
            ]
            out.append((f, w, tuple(items)))
        elif f == 5:  # Plural: 1=repeated Entry (4=item Item)
            items = [
                (sf, sw, _norm_res_compound_entry(sv, set(), {4})) if sf == 1 and sw == 2 else (sf, sw, sv)
                for sf, sw, sv in _proto_fields(v)
            ]
            out.append((f, w, tuple(items)))
        else:
            out.append((f, w, v))
    return tuple(out)


def _norm_res_value(data):
    out = []
    for f, w, v in _proto_fields(data):
        if f in (1, 2):  # Source, comment
            continue
        if f == 4 and w == 2:
            out.append((f, w, _norm_res_item(v)))
        elif f == 5 and w == 2:
            out.append((f, w, _norm_res_compound(v)))
        else:
            out.append((f, w, v))
    return tuple(out)


def _norm_res_strip_source_comment(data, skip=(1, 2)):
    return tuple((f, w, v) for f, w, v in _proto_fields(data) if f not in skip)


def parse_resources_table(data):
    """Parse aapt.pb.ResourceTable into (package_ids, normalized_table)."""
    package_ids = {}
    table = {}
    for field_num, wire_type, val in _proto_fields(data):
        if field_num != 2 or wire_type != 2:
            continue
        pkg_id = pkg_name = None
        types = {}
        for p_num, p_wire, p_val in _proto_fields(val):
            if p_num == 1 and p_wire == 2:
                for id_num, id_wire, id_val in _proto_fields(p_val):
                    if id_num == 1 and id_wire == 0:
                        pkg_id = int(id_val)
            elif p_num == 2 and p_wire == 2:
                pkg_name = _decode_utf8(p_val)
            elif p_num == 3 and p_wire == 2:
                type_id = type_name = None
                entries = {}
                for t_num, t_wire, t_val in _proto_fields(p_val):
                    if t_num == 1 and t_wire == 2:
                        for tid_num, tid_wire, tid_val in _proto_fields(t_val):
                            if tid_num == 1 and tid_wire == 0:
                                type_id = int(tid_val)
                    elif t_num == 2 and t_wire == 2:
                        type_name = _decode_utf8(t_val)
                    elif t_num == 3 and t_wire == 2:
                        entry_id = 0
                        entry_name = ""
                        visibility = None
                        config_values = []
                        extras = []
                        for e_num, e_wire, e_val in _proto_fields(t_val):
                            if e_num == 1 and e_wire == 2:
                                entry_id = 0
                                for eid_num, eid_wire, eid_val in _proto_fields(e_val):
                                    if eid_num == 1 and eid_wire == 0:
                                        entry_id = int(eid_val)
                            elif e_num == 2 and e_wire == 2:
                                entry_name = _decode_utf8(e_val)
                            elif e_num == 3 and e_wire == 2:
                                visibility = _norm_res_strip_source_comment(e_val, skip=(2, 3))
                            elif e_num in (4, 5) and e_wire == 2:
                                extras.append((e_num, _norm_res_strip_source_comment(e_val, skip=(1, 2))))
                            elif e_num == 6 and e_wire == 2:
                                cv = tuple(
                                    (c_num, c_wire, _norm_res_value(c_val)) if c_num == 2 and c_wire == 2 else (c_num, c_wire, c_val)
                                    for c_num, c_wire, c_val in _proto_fields(e_val)
                                )
                                config_values.append(cv)
                            elif e_num == 7 and e_wire == 2:
                                extras.append((e_num, _norm_res_strip_source_comment(e_val, skip=(1,))))
                            else:
                                extras.append((e_num, e_wire, e_val))
                        key = (entry_id, entry_name)
                        if key in entries:
                            raise Blocked("duplicate resource entry in resources.pb")
                        entries[key] = (visibility, tuple(config_values), tuple(extras))
                if type_id is None or not type_name:
                    raise Blocked("malformed resources.pb type entry")
                if type_name in types:
                    raise Blocked("duplicate type entry in resources.pb")
                types[type_name] = (type_id, entries)
        if pkg_name is None or pkg_id is None:
            raise Blocked("malformed resources.pb package entry")
        if pkg_name in package_ids:
            raise Blocked("duplicate package entry in resources.pb")
        package_ids[pkg_name] = pkg_id
        table[pkg_name] = (pkg_id, types)
    if not package_ids:
        raise Blocked("empty resources.pb package table")
    return package_ids, table


def parse_resources_package_ids(data):
    package_ids, _ = parse_resources_table(data)
    return package_ids


def parse_dependencies_pb(data, side):
    """Parse AppDependencies protobuf into digest-bearing Maven libs and metadata-only count."""
    digest_libs = {}
    metadata_only = 0
    for field_num, wire_type, val in _proto_fields(data):
        if field_num != 1 or wire_type != 2:
            continue
        group = artifact = version = None
        digest = None
        for l_num, l_wire, l_val in _proto_fields(val):
            if l_num == 1 and l_wire == 2:
                for m_num, m_wire, m_val in _proto_fields(l_val):
                    if m_num == 1 and m_wire == 2:
                        group = _decode_utf8(m_val)
                    elif m_num == 2 and m_wire == 2:
                        artifact = _decode_utf8(m_val)
                    elif m_num == 5 and m_wire == 2:
                        version = _decode_utf8(m_val)
            elif l_num == 2 and l_wire == 2:
                for d_num, d_wire, d_val in _proto_fields(l_val):
                    if d_num == 1 and d_wire == 2:
                        if len(d_val) != 32:
                            raise Blocked(f"invalid SHA-256 library digest in {side} dependencies.pb")
                        digest = d_val.hex()
        if digest is None:
            metadata_only += 1
            continue
        if not group or not artifact or not version:
            raise Blocked(f"malformed Maven library entry in {side} dependencies.pb")
        coord = (group, artifact, version)
        if coord in digest_libs and digest_libs[coord] != digest:
            raise Blocked(f"conflicting library digest in {side} dependencies.pb")
        digest_libs[coord] = digest
    return digest_libs, metadata_only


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


def _read_uleb128(data, pos, side):
    value = 0
    shift = 0
    length = len(data)
    for _ in range(5):
        if pos >= length:
            raise Blocked(f"corrupted DEX structure in {side} AAB")
        byte = data[pos]
        pos += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, pos
        shift += 7
    raise Blocked(f"corrupted DEX structure in {side} AAB")


def _parse_dex_bytes(data, side):
    if len(data) < 0x70 or not data.startswith(b"dex\n") or data[7:8] != b"\0":
        raise Blocked(f"invalid DEX header in {side} AAB")
    version = data[4:7]
    if not version.isdigit():
        raise Blocked(f"invalid DEX version in {side} AAB")
    file_size, header_size = struct.unpack_from("<II", data, 32)
    string_ids_size, string_ids_off, type_ids_size, type_ids_off = struct.unpack_from("<IIII", data, 56)
    method_ids_size, = struct.unpack_from("<I", data, 88)
    class_defs_size, class_defs_off = struct.unpack_from("<II", data, 96)
    if file_size != len(data) or header_size != 0x70 or class_defs_size == 0:
        raise Blocked(f"corrupted DEX structure in {side} AAB")
    if (
        string_ids_off + string_ids_size * 4 > file_size
        or type_ids_off + type_ids_size * 4 > file_size
        or class_defs_off + class_defs_size * 32 > file_size
    ):
        raise Blocked(f"corrupted DEX structure in {side} AAB")

    classes = set()
    for idx in range(class_defs_size):
        type_idx, = struct.unpack_from("<I", data, class_defs_off + idx * 32)
        if type_idx >= type_ids_size:
            raise Blocked(f"corrupted DEX structure in {side} AAB")
        desc_idx, = struct.unpack_from("<I", data, type_ids_off + type_idx * 4)
        if desc_idx >= string_ids_size:
            raise Blocked(f"corrupted DEX structure in {side} AAB")
        str_off, = struct.unpack_from("<I", data, string_ids_off + desc_idx * 4)
        if str_off >= file_size:
            raise Blocked(f"corrupted DEX structure in {side} AAB")
        _, start = _read_uleb128(data, str_off, side)
        end = data.find(b"\0", start)
        if end < 0:
            raise Blocked(f"corrupted DEX structure in {side} AAB")
        try:
            desc = data[start:end].decode("utf-8")
        except UnicodeDecodeError:
            raise Blocked(f"corrupted DEX structure in {side} AAB") from None
        if not (desc.startswith("L") and desc.endswith(";") and len(desc) > 2):
            raise Blocked(f"corrupted DEX structure in {side} AAB")
        cls_name = desc[1:-1].replace("/", ".")
        if cls_name in classes:
            raise Blocked(f"duplicate class definition in {side} DEX")
        classes.add(cls_name)

    return {
        "version": version.decode("ascii"),
        "class_defs_size": class_defs_size,
        "method_ids_size": method_ids_size,
        "size": file_size,
        "crc32": zlib.crc32(data) & 0xFFFFFFFF,
        "sha256": hashlib.sha256(data).hexdigest(),
        "classes": frozenset(classes),
    }


def _validate_dex_bytes(data, side):
    parsed = _parse_dex_bytes(data, side)
    return parsed["version"], parsed["class_defs_size"]


def _payload_bucket(name):
    parts = name.split("/")
    if len(parts) >= 2:
        if parts[1] in ("res", "assets", "lib", "root"):
            return parts[1]
        if parts[1] in ("native.pb", "assets.pb"):
            return "pb"
    return "other"


def _compression_bucket(name):
    if name == "BundleConfig.pb" or name.startswith("BUNDLE-METADATA/"):
        return "metadata"
    if MODULE_DEX_RE.fullmatch(name):
        return "dex"
    if MODULE_SERVICE_RE.fullmatch(name):
        return "services"
    parts = name.split("/")
    if len(parts) >= 2:
        if parts[1] in ("manifest", "resources.pb", "native.pb", "assets.pb"):
            return "pb"
        if parts[1] in ("res", "assets", "lib", "root"):
            return parts[1]
    return "other"


def parse_r8_json_details(raw, side):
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

    min_api_raw = options.get("minApiLevel")
    min_api = str(min_api_raw) if min_api_raw is not None else None
    keep_attrs_raw = options.get("keepAttributes")
    if keep_attrs_raw is not None and not isinstance(keep_attrs_raw, dict):
        raise Blocked(f"invalid keepAttributes in {side} r8.json")
    keep_attributes = (
        tuple(sorted((str(k), bool(v)) for k, v in keep_attrs_raw.items()))
        if isinstance(keep_attrs_raw, dict)
        else None
    )

    res_opt = data.get("resourceOptimization")
    if res_opt is not None and not isinstance(res_opt, dict):
        raise Blocked(f"invalid resourceOptimization in {side} r8.json")
    optimized_resource_shrinking = (
        res_opt.get("isOptimizedShrinkingEnabled") if isinstance(res_opt, dict) else None
    )

    startup_opt = data.get("startupOptimization")
    if startup_opt is not None and not isinstance(startup_opt, dict):
        raise Blocked(f"invalid startupOptimization in {side} r8.json")
    dex_layout_optimization = (
        bool(startup_opt.get("isDexLayoutOptimizationEnabled", False))
        if isinstance(startup_opt, dict)
        else False
    )
    profile_guided_optimization = (
        bool(startup_opt.get("isProfileGuidedOptimizationEnabled", False))
        if isinstance(startup_opt, dict)
        else False
    )

    dex_file_fingerprints = None
    startup_dex = False
    if "dexFiles" in data:
        dex_files = data["dexFiles"]
        if not isinstance(dex_files, list) or not dex_files:
            raise Blocked(f"invalid dexFiles in {side} r8.json")
        dex_file_fingerprints = Counter()
        for entry in dex_files:
            if not isinstance(entry, dict):
                raise Blocked(f"invalid dexFiles entry in {side} r8.json")
            size = entry.get("sizeInBytes")
            checksum = entry.get("checksum")
            if (
                isinstance(size, bool)
                or not isinstance(size, int)
                or size < 0x70
                or not isinstance(checksum, str)
                or not HEX64_RE.fullmatch(checksum)
            ):
                raise Blocked(f"invalid dexFiles checksum in {side} r8.json")
            dex_file_fingerprints[(size, checksum.lower())] += 1
            if entry.get("startup") is True:
                startup_dex = True

    meta = {
        "version": version.strip(),
        "min_api": min_api,
        "shrinking": options.get("isShrinkingEnabled"),
        "obfuscation": options.get("isObfuscationEnabled"),
        "optimization": options.get("isOptimizationsEnabled", options.get("isOptimizationEnabled")),
        "access_modification": options.get("isAccessModificationEnabled"),
        "proguard_compat": options.get("isProGuardCompatibilityModeEnabled"),
        "repackage_classes": options.get("isRepackageClassesEnabled"),
        "flatten_package_hierarchy": options.get("isFlattenPackageHierarchyEnabled"),
        "proto_lite_optimization": options.get("isProtoLiteOptimizationEnabled"),
        "keep_attributes": keep_attributes,
        "optimized_resource_shrinking": optimized_resource_shrinking,
        "dex_layout_optimization": dex_layout_optimization,
        "profile_guided_optimization": profile_guided_optimization,
        "startup_dex": startup_dex,
    }
    return meta, dex_file_fingerprints


def parse_r8_json(raw, side):
    meta, _ = parse_r8_json_details(raw, side)
    return meta


def parse_proguard_map_details(raw, side):
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise Blocked(f"invalid UTF-8 in {side} proguard.map") from None
    classes = set()
    compose = Counter()
    obf_to_orig = {}
    orig_to_obf = {}
    synth_classes = set()
    inlined_classes = set()
    current_orig = None
    in_compose = False
    seen_member = False

    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        if not line.startswith(" ") and " -> " in line and line.rstrip().endswith(":"):
            original, obfuscated = line.rstrip()[:-1].split(" -> ", 1)
            original, obfuscated = original.strip(), obfuscated.strip()
            if original and obfuscated:
                classes.add(original)
                orig_to_obf[original] = obfuscated
                if obfuscated in obf_to_orig and obf_to_orig[obfuscated] != original:
                    raise Blocked(f"ambiguous obfuscated class mapping in {side} proguard.map")
                obf_to_orig[obfuscated] = original
                if "$$ExternalSynthetic" in original:
                    synth_classes.add(original)
            current_orig = original or None
            in_compose = line.strip() == "ComposeStackTrace -> $$compose:"
            seen_member = False
        elif current_orig is not None:
            if line.startswith("    #"):
                if (
                    not seen_member
                    and not line.startswith("      ")
                    and '"com.android.tools.r8.synthesized"' in line
                ):
                    synth_classes.add(current_orig)
            elif line.startswith(" ") and " -> " in line:
                seen_member = True
                if in_compose:
                    compose[line.strip()] += 1
                else:
                    left = line.split(" -> ", 1)[0].strip()
                    if "(" in left:
                        before_paren = left.split("(", 1)[0]
                        if " " in before_paren:
                            member_ref = before_paren.rsplit(" ", 1)[1]
                            if "." in member_ref:
                                inlined_classes.add(member_ref.rsplit(".", 1)[0])
    if not classes:
        raise Blocked(f"empty or invalid R8 proguard.map in {side} AAB")
    kept_classes = {
        orig
        for orig, obf in orig_to_obf.items()
        if orig == obf and orig not in synth_classes and orig != "ComposeStackTrace"
    }
    return {
        "classes": classes,
        "compose": compose,
        "obf_to_orig": obf_to_orig,
        "orig_to_obf": orig_to_obf,
        "synth_classes": synth_classes,
        "kept_classes": kept_classes,
        "inlined_classes": inlined_classes,
    }


def parse_proguard_map(raw, side):
    details = parse_proguard_map_details(raw, side)
    return details["classes"], details["compose"]


def validate_baseline_profile(prof_bytes, profm_bytes, base_dex_meta, side):
    if (
        len(prof_bytes) < 8
        or not prof_bytes.startswith(b"pro\0")
        or not prof_bytes[4:7].isdigit()
        or prof_bytes[7:8] != b"\0"
    ):
        raise Blocked(f"invalid baseline profile header in {side} AAB")
    if (
        len(profm_bytes) < 8
        or not profm_bytes.startswith(b"prm\0")
        or not profm_bytes[4:7].isdigit()
        or profm_bytes[7:8] != b"\0"
    ):
        raise Blocked(f"invalid baseline profile header in {side} AAB")

    if prof_bytes[4:8] == b"010\0":
        if len(prof_bytes) < 17:
            raise Blocked(f"corrupted baseline profile payload in {side} AAB")
        num_dex, uncomp_size, comp_size = struct.unpack_from("<BII", prof_bytes, 8)
        if num_dex == 0 or 17 + comp_size != len(prof_bytes):
            raise Blocked(f"corrupted baseline profile payload in {side} AAB")
        try:
            body = zlib.decompress(prof_bytes[17:])
        except zlib.error:
            raise Blocked(f"corrupted baseline profile payload in {side} AAB") from None
        if len(body) != uncomp_size:
            raise Blocked(f"corrupted baseline profile payload in {side} AAB")
        off = 0
        prof_dex = {}
        for _ in range(num_dex):
            if off + 16 > len(body):
                raise Blocked(f"corrupted baseline profile payload in {side} AAB")
            pk_sz, _type_cnt, _hot_sz, dex_crc32, num_mids = struct.unpack_from("<HHIII", body, off)
            off += 16
            if off + pk_sz > len(body):
                raise Blocked(f"corrupted baseline profile payload in {side} AAB")
            pk = _decode_utf8(body[off:off + pk_sz])
            off += pk_sz
            if pk in prof_dex:
                raise Blocked(f"duplicate DEX entry in {side} baseline profile")
            prof_dex[pk] = (dex_crc32, num_mids)
        expected_dex = {
            dex_name: (info["crc32"], info["method_ids_size"])
            for dex_name, info in base_dex_meta.items()
        }
        if prof_dex != expected_dex:
            raise Blocked(f"baseline profile does not match DEX checksums in {side} AAB")

    if profm_bytes[4:8] == b"002\0":
        if len(profm_bytes) < 18:
            raise Blocked(f"corrupted baseline profile metadata in {side} AAB")
        num_dex, uncomp_size, comp_size = struct.unpack_from("<HII", profm_bytes, 8)
        if num_dex != len(base_dex_meta) or 18 + comp_size != len(profm_bytes):
            raise Blocked(f"corrupted baseline profile metadata in {side} AAB")
        try:
            body = zlib.decompress(profm_bytes[18:])
        except zlib.error:
            raise Blocked(f"corrupted baseline profile metadata in {side} AAB") from None
        if len(body) != uncomp_size:
            raise Blocked(f"corrupted baseline profile metadata in {side} AAB")


def _parse_app_metadata(raw, side):
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise Blocked(f"invalid UTF-8 in {side} app-metadata.properties") from None
    props = {}
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith(("#", "!")):
            continue
        if "=" not in stripped:
            raise Blocked(f"malformed app-metadata.properties in {side} AAB")
        key, val = stripped.split("=", 1)
        key = key.strip()
        if not key:
            raise Blocked(f"malformed app-metadata.properties in {side} AAB")
        props[key] = val.strip()
    if not props:
        raise Blocked(f"empty app-metadata.properties in {side} AAB")
    return props


def _parse_service_loader_entry(raw_iface, raw_bytes, obf_to_orig, mod_dex_classes, side):
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise Blocked(f"invalid UTF-8 in {side} service loader entry") from None
    providers = []
    for line in text.splitlines():
        cleaned = line.split("#", 1)[0].strip()
        if not cleaned:
            continue
        if cleaned not in mod_dex_classes:
            raise Blocked(f"service loader provider missing from {side} DEX")
        orig_impl = obf_to_orig.get(cleaned, cleaned)
        impl_obf = cleaned in obf_to_orig and obf_to_orig[cleaned] != cleaned
        providers.append((orig_impl, impl_obf))
    if not providers:
        raise Blocked(f"empty service loader entry in {side} AAB")
    orig_iface = obf_to_orig.get(raw_iface, raw_iface)
    iface_obf = raw_iface in obf_to_orig and obf_to_orig[raw_iface] != raw_iface
    return orig_iface, (iface_obf, tuple(sorted(providers)))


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


def _compare_r8_reports(ref, cand, reference_r8, candidate_r8, report):
    """Both modes bind each mapping to its AAB. Qualification stops at the first difference."""
    ref_map, ref_cfg, ref_seeds = _locate_r8_reports(reference_r8, "reference")
    cand_map, cand_cfg, cand_seeds = _locate_r8_reports(candidate_r8, "candidate")
    for side, path, bundle in (("reference", ref_map, ref), ("candidate", cand_map, cand)):
        try:
            matches = path.read_bytes() == bundle["proguard_map_bytes"]
        except OSError:
            raise Blocked(f"unreadable R8 mapping.txt for {side}") from None
        if not matches:
            report("r8_reports", f"{side} R8 mapping.txt does not match AAB proguard.map")

    ref_rules = parse_r8_configuration(ref_cfg, "reference")
    cand_rules = parse_r8_configuration(cand_cfg, "candidate")
    if ref_rules != cand_rules:
        only_ref, only_cand = _compare_counter(ref_rules, cand_rules)
        report("r8_configuration", f"R8 configuration rules differ (only_gradle={only_ref} only_tandoor={only_cand})")

    seeds_count = 0
    if (ref_seeds is None) != (cand_seeds is None):
        report("r8_seeds", "R8 seeds.txt presence differs")
    elif ref_seeds is not None:
        ref_entries = parse_r8_seeds(ref_seeds, "reference")
        cand_entries = parse_r8_seeds(cand_seeds, "candidate")
        if ref_entries != cand_entries:
            only_ref, only_cand = _compare_counter(ref_entries, cand_entries)
            report("r8_seeds", f"R8 seeds differ (only_gradle={only_ref} only_tandoor={only_cand})")
        seeds_count = sum(ref_entries.values())
    return sum(ref_rules.values()), seeds_count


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
            base_res_pkgs, base_res_table = parse_resources_table(archive.read("base/resources.pb"))
            resource_packages = {"base": base_res_pkgs}
            resource_tables = {"base": base_res_table}
            for mod in modules:
                if mod == "base":
                    continue
                m_entry = f"{mod}/manifest/AndroidManifest.xml"
                if m_entry not in name_set:
                    raise Blocked(f"missing module manifest in {side} AAB")
                manifests[mod] = parse_xml_root(archive.read(m_entry))
                r_entry = f"{mod}/resources.pb"
                if r_entry in name_set:
                    mod_res_pkgs, mod_res_table = parse_resources_table(archive.read(r_entry))
                    resource_packages[mod] = mod_res_pkgs
                    resource_tables[mod] = mod_res_table

            dex_versions, dex_counts, dex_classes_total = set(), Counter(), 0
            dex_classes_by_mod = {mod: set() for mod in modules}
            base_dex_meta = {}
            for name in file_names:
                parts = name.split("/")
                if len(parts) >= 2 and parts[0] in modules and parts[1] == "dex":
                    m = MODULE_DEX_RE.fullmatch(name)
                    if not m:
                        raise Blocked(f"unexpected DEX entry layout in {side} AAB")
                    mod = m.group(1)
                    dex_info = _parse_dex_bytes(archive.read(name), side)
                    dex_versions.add(dex_info["version"])
                    dex_counts[mod] += 1
                    dex_classes_total += dex_info["class_defs_size"]
                    overlap = dex_classes_by_mod[mod] & dex_info["classes"]
                    if overlap:
                        raise Blocked(f"duplicate class definition across {side} DEX files")
                    dex_classes_by_mod[mod].update(dex_info["classes"])
                    if mod == "base":
                        base_dex_meta[name[len("base/dex/"):]] = dex_info
            if "base/dex/classes.dex" not in name_set or dex_counts["base"] < 1:
                raise Blocked(f"missing base DEX in {side} AAB")
            if len(dex_versions) != 1:
                raise Blocked(f"inconsistent DEX versions in {side} AAB")

            missing_components = {}
            base_dex_classes = dex_classes_by_mod["base"]
            for tag, cls_names in identity["components"].items():
                missing_count = sum(1 for cls_name in cls_names if cls_name not in base_dex_classes)
                if missing_count:
                    missing_components[tag] = missing_count
            if missing_components:
                raise Blocked(f"missing manifest component classes in {side} DEX ({missing_components})")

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
            r8_meta, r8_dex_fps = parse_r8_json_details(archive.read(R8_METADATA_ENTRY), side)
            if r8_dex_fps is not None:
                actual_dex_fps = Counter((info["size"], info["sha256"]) for info in base_dex_meta.values())
                if r8_dex_fps != actual_dex_fps:
                    raise Blocked(f"{side} r8.json dexFiles does not match AAB DEX payload")

            if PROGUARD_MAP_ENTRY not in name_set:
                raise Blocked(f"missing R8 proguard.map in {side} AAB")
            proguard_map_bytes = archive.read(PROGUARD_MAP_ENTRY)
            pg_details = parse_proguard_map_details(proguard_map_bytes, side)

            has_profile = PROFILE_ENTRY in name_set
            if has_profile != (PROFILE_META_ENTRY in name_set):
                raise Blocked(f"incomplete baseline profile metadata in {side} AAB")
            if has_profile:
                validate_baseline_profile(
                    archive.read(PROFILE_ENTRY),
                    archive.read(PROFILE_META_ENTRY),
                    base_dex_meta,
                    side,
                )

            has_app_metadata = APP_METADATA_ENTRY in name_set
            app_metadata = (
                _parse_app_metadata(archive.read(APP_METADATA_ENTRY), side)
                if has_app_metadata
                else None
            )

            has_dependencies = DEPENDENCIES_ENTRY in name_set
            dependencies_digest_libs, dependencies_metadata_only = (
                parse_dependencies_pb(archive.read(DEPENDENCIES_ENTRY), side)
                if has_dependencies
                else ({}, 0)
            )

            debug_symbols = {
                n: hashlib.sha256(archive.read(n)).hexdigest()
                for n in file_names
                if n.startswith(DEBUG_SYMBOLS_PREFIX)
            }

            payload_entries = {}
            services = {}
            compress_types = {}
            for name in file_names:
                if _is_signature_entry(name):
                    continue
                ctype = archive.getinfo(name).compress_type
                svc_match = MODULE_SERVICE_RE.fullmatch(name)
                if svc_match:
                    mod, raw_iface = svc_match.group(1), svc_match.group(2)
                    orig_iface, svc_val = _parse_service_loader_entry(
                        raw_iface,
                        archive.read(name),
                        pg_details["obf_to_orig"],
                        dex_classes_by_mod.get(mod, set()),
                        side,
                    )
                    svc_key = (mod, orig_iface)
                    if svc_key in services:
                        raise Blocked(f"duplicate deobfuscated service loader entry in {side} AAB")
                    services[svc_key] = svc_val
                    compress_types[("service", mod, orig_iface)] = (ctype, "services")
                    continue
                if not MODULE_DEX_RE.fullmatch(name):
                    compress_types[("entry", name)] = (ctype, _compression_bucket(name))
                if (
                    name == "BundleConfig.pb"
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
                "resource_tables": resource_tables,
                "dex_version": next(iter(dex_versions)),
                "dex_files": sum(dex_counts.values()),
                "dex_class_defs": dex_classes_total,
                "abis": frozenset(abis),
                "native_hashes": native_hashes,
                "native_pb": native_pb_by_mod,
                "assets_pb": assets_pb_by_mod,
                "payload_entries": payload_entries,
                "services": services,
                "compress_types": compress_types,
                "r8_meta": r8_meta,
                "proguard_map_bytes": proguard_map_bytes,
                "r8_classes": pg_details["classes"],
                "r8_kept_classes": pg_details["kept_classes"],
                "r8_synth_classes": pg_details["synth_classes"],
                "r8_inlined_classes": pg_details["inlined_classes"],
                "compose_map": pg_details["compose"],
                "has_profile": has_profile,
                "has_app_metadata": has_app_metadata,
                "app_metadata": app_metadata,
                "has_dependencies": has_dependencies,
                "dependencies_digest_libs": dependencies_digest_libs,
                "dependencies_metadata_only": dependencies_metadata_only,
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


def _diff_resource_tables(ref_tables, cand_tables):
    """Return redacted per-resource-type diff counts across all modules."""
    diffs = {}
    for mod in sorted(ref_tables.keys() | cand_tables.keys()):
        left_mod = ref_tables.get(mod, {})
        right_mod = cand_tables.get(mod, {})
        for pkg in sorted(left_mod.keys() | right_mod.keys()):
            left_types = left_mod.get(pkg, (None, {}))[1]
            right_types = right_mod.get(pkg, (None, {}))[1]
            for type_name in sorted(left_types.keys() | right_types.keys()):
                label = type_name if type_name in STANDARD_RESOURCE_TYPES else "other"
                ltid, lentries = left_types.get(type_name, (None, {}))
                rtid, rentries = right_types.get(type_name, (None, {}))
                only_l = len(lentries.keys() - rentries.keys())
                only_r = len(rentries.keys() - lentries.keys())
                changed = sum(1 for k in (lentries.keys() & rentries.keys()) if lentries[k] != rentries[k])
                if ltid != rtid or only_l or only_r or changed:
                    prev = diffs.get(label, [0, 0, 0, False])
                    prev[0] += only_l
                    prev[1] += only_r
                    prev[2] += changed
                    prev[3] = prev[3] or (ltid != rtid)
                    diffs[label] = prev
    return diffs


def _format_resource_table_diff(diffs):
    parts = []
    for label in sorted(diffs):
        only_l, only_r, changed, tid_diff = diffs[label]
        items = []
        if tid_diff:
            items.append("type_id")
        if only_l:
            items.append(f"only_gradle={only_l}")
        if only_r:
            items.append(f"only_tandoor={only_r}")
        if changed:
            items.append(f"changed={changed}")
        parts.append(f"{label}:{'/'.join(items)}")
    return f"AAB resource table differs ({', '.join(parts)})"


def _format_r8_class_diff(ref, cand):
    only_ref_cls = ref["r8_classes"] - cand["r8_classes"]
    only_cand_cls = cand["r8_classes"] - ref["r8_classes"]
    synth_ref = len(only_ref_cls & ref["r8_synth_classes"])
    synth_cand = len(only_cand_cls & cand["r8_synth_classes"])
    real_ref = only_ref_cls - ref["r8_synth_classes"]
    real_cand = only_cand_cls - cand["r8_synth_classes"]
    merged_ref = len(real_ref & cand["r8_inlined_classes"])
    merged_cand = len(real_cand & ref["r8_inlined_classes"])
    unmerged_ref = len(real_ref - cand["r8_inlined_classes"])
    unmerged_cand = len(real_cand - ref["r8_inlined_classes"])
    return (
        f"R8 mapping classes differ (only_gradle={len(only_ref_cls)} only_tandoor={len(only_cand_cls)}; "
        f"synth={synth_ref}/{synth_cand} merged={merged_ref}/{merged_cand} "
        f"unmerged={unmerged_ref}/{unmerged_cand})"
    )


def _collect_aab_diffs(
    ref,
    cand,
    *,
    expected_package=None,
    expected_version_code=None,
    expected_version_name=None,
    expected_abi_set=None,
    include_r8_meta=True,
    include_r8_map=True,
):
    findings = []

    def add(category, message):
        findings.append({"category": category, "message": message})

    # Identity & manifest checks
    id_diffs = [
        field
        for field in ("package", "version_code", "version_name", "min_sdk", "target_sdk", "launchers")
        if ref["identity"][field] != cand["identity"][field]
    ]
    if id_diffs:
        add("identity", f"AAB identity differs ({', '.join(id_diffs)})")
    if expected_package is not None and ref["identity"]["package"] != expected_package:
        add("identity", "AAB package does not match expected package")
    if expected_version_code is not None and ref["identity"]["version_code"] != expected_version_code:
        add("identity", "AAB versionCode does not match expected versionCode")
    if expected_version_name is not None and ref["identity"]["version_name"] != expected_version_name:
        add("identity", "AAB versionName does not match expected versionName")

    if ref["modules"] != cand["modules"]:
        add("modules", f"AAB module inventory differs (gradle={len(ref['modules'])} tandoor={len(cand['modules'])})")
    if ref["manifests"] != cand["manifests"]:
        add("manifest", "AAB decoded manifest differs")
    if ref["resource_packages"] != cand["resource_packages"]:
        add("resources", "AAB resource package table differs")
    else:
        res_diffs = _diff_resource_tables(ref["resource_tables"], cand["resource_tables"])
        if res_diffs:
            add("resources", _format_resource_table_diff(res_diffs))
    if ref["bundle_config"] != cand["bundle_config"]:
        add("bundle_config", "AAB BundleConfig.pb semantics differ")
    if ref["dex_version"] != cand["dex_version"]:
        add("dex", "AAB DEX version differs")

    # ABI & native library checks
    if ref["abis"] != cand["abis"]:
        add(
            "abi",
            f"AAB ABIs differ (only_gradle={sorted(ref['abis'] - cand['abis'])} "
            f"only_tandoor={sorted(cand['abis'] - ref['abis'])})",
        )
    if expected_abi_set is not None and ref["abis"] != expected_abi_set:
        add(
            "abi",
            f"AAB ABIs do not match expected (missing={sorted(expected_abi_set - ref['abis'])} "
            f"extra={sorted(ref['abis'] - expected_abi_set)})",
        )
    if ref["native_pb"] != cand["native_pb"]:
        add("native", "AAB native.pb metadata differs")
    if ref["native_hashes"].keys() != cand["native_hashes"].keys():
        add(
            "native",
            f"AAB native library inventory differs ("
            f"only_gradle={len(ref['native_hashes'].keys() - cand['native_hashes'].keys())} "
            f"only_tandoor={len(cand['native_hashes'].keys() - ref['native_hashes'].keys())})",
        )
    else:
        native_diffs = sum(1 for k, v in ref["native_hashes"].items() if cand["native_hashes"][k] != v)
        if native_diffs:
            add("native", f"AAB native library payload differs (count={native_diffs})")

    # Non-DEX release payload & metadata checks
    if ref["assets_pb"] != cand["assets_pb"]:
        add("assets", "AAB assets.pb metadata differs")

    only_ref_svcs = ref["services"].keys() - cand["services"].keys()
    only_cand_svcs = cand["services"].keys() - ref["services"].keys()
    if only_ref_svcs or only_cand_svcs:
        add(
            "services",
            f"AAB service loader inventory differs (only_gradle={len(only_ref_svcs)} only_tandoor={len(only_cand_svcs)})",
        )
    else:
        svc_diffs = sum(1 for k, v in ref["services"].items() if cand["services"][k] != v)
        if svc_diffs:
            add("services", f"AAB service loader entries differ (count={svc_diffs})")

    only_ref_entries = ref["payload_entries"].keys() - cand["payload_entries"].keys()
    only_cand_entries = cand["payload_entries"].keys() - ref["payload_entries"].keys()
    if only_ref_entries or only_cand_entries:
        add(
            "payload",
            f"AAB payload inventory differs ("
            f"only_gradle={dict(Counter(_payload_bucket(n) for n in only_ref_entries))} "
            f"only_tandoor={dict(Counter(_payload_bucket(n) for n in only_cand_entries))})",
        )
    else:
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
            add("payload", f"AAB payload differs ({dict(payload_diffs)})")

    comp_diffs = Counter()
    for key in ref["compress_types"].keys() & cand["compress_types"].keys():
        l_type, bucket = ref["compress_types"][key]
        r_type, _ = cand["compress_types"][key]
        if l_type != r_type:
            comp_diffs[bucket] += 1
    if comp_diffs:
        add("compression", f"AAB ZIP compression differs ({dict(comp_diffs)})")

    if ref["has_profile"] != cand["has_profile"]:
        add("profile", "AAB baseline profile presence differs")
    if ref["has_app_metadata"] != cand["has_app_metadata"]:
        add("app_metadata", "AAB app-metadata.properties presence differs")
    elif ref["app_metadata"] != cand["app_metadata"]:
        add("app_metadata", "AAB app-metadata.properties differs")

    if ref["has_dependencies"] != cand["has_dependencies"]:
        add("dependencies", "AAB dependencies.pb presence differs")
    elif ref["has_dependencies"]:
        r_libs, c_libs = ref["dependencies_digest_libs"], cand["dependencies_digest_libs"]
        if r_libs.keys() != c_libs.keys():
            add(
                "dependencies",
                f"AAB dependencies.pb libraries differ ("
                f"only_gradle={len(r_libs.keys() - c_libs.keys())} "
                f"only_tandoor={len(c_libs.keys() - r_libs.keys())})",
            )
        else:
            dig_diffs = sum(1 for k, v in r_libs.items() if c_libs[k] != v)
            if dig_diffs:
                add("dependencies", f"AAB dependencies.pb library digests differ (count={dig_diffs})")

    if ref["debug_symbols"].keys() != cand["debug_symbols"].keys():
        add(
            "debug_symbols",
            f"AAB native debug symbols inventory differs ("
            f"only_gradle={len(ref['debug_symbols'].keys() - cand['debug_symbols'].keys())} "
            f"only_tandoor={len(cand['debug_symbols'].keys() - ref['debug_symbols'].keys())})",
        )
    else:
        sym_diffs = sum(1 for k, v in ref["debug_symbols"].items() if cand["debug_symbols"][k] != v)
        if sym_diffs:
            add("debug_symbols", f"AAB native debug symbols payload differs (count={sym_diffs})")

    if include_r8_meta and ref["r8_meta"] != cand["r8_meta"]:
        changed = [k for k in ref["r8_meta"] if ref["r8_meta"][k] != cand["r8_meta"][k]]
        add("r8_metadata", f"R8 build metadata differs ({', '.join(changed)})")

    if include_r8_map:
        if ref["compose_map"] != cand["compose_map"]:
            only_ref, only_cand = _compare_counter(ref["compose_map"], cand["compose_map"])
            add(
                "r8_compose",
                f"R8 Compose stack trace entries differ (only_gradle={only_ref} only_tandoor={only_cand})",
            )
        only_ref_kept = ref["r8_kept_classes"] - cand["r8_kept_classes"]
        only_cand_kept = cand["r8_kept_classes"] - ref["r8_kept_classes"]
        if only_ref_kept or only_cand_kept:
            add(
                "r8_kept_classes",
                f"R8 kept unobfuscated classes differ (only_gradle={len(only_ref_kept)} only_tandoor={len(only_cand_kept)})",
            )
        if ref["r8_classes"] != cand["r8_classes"]:
            add("r8_classes", _format_r8_class_diff(ref, cand))

    return findings


def _check_signing_structure_only(aab, side):
    """Lightweight read-only ZIP manifest digest check for diagnostics mode (not qualification)."""
    try:
        with ZipFile(aab) as archive:
            names = archive.namelist()
            if len(names) != len(set(names)):
                raise Blocked(f"duplicate ZIP entries in {side} AAB")
            if "META-INF/MANIFEST.MF" not in names:
                return f"missing META-INF/MANIFEST.MF in {side} AAB"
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
            if not sf_stems or not block_stems or sf_stems != block_stems:
                return f"missing or mismatched JAR signature entries in {side} AAB"
            manifest_digests = parse_manifest_digests(archive.read("META-INF/MANIFEST.MF"))
            missing = sum(1 for n in payload_entries if n not in manifest_digests)
            if missing:
                return f"unsigned manifest entries in {side} AAB (count={missing})"
            weak = sum(1 for n in payload_entries if not manifest_digests[n])
            if weak:
                return f"weak or missing strong digest in {side} AAB manifest (count={weak})"
            return None
    except BadZipFile:
        raise Blocked(f"invalid ZIP archive for {side} AAB") from None
    except OSError:
        raise Blocked(f"unreadable {side} AAB") from None


def _is_unsigned_aab(aab, side):
    try:
        with ZipFile(aab) as archive:
            names = archive.namelist()
            if len(names) != len(set(names)):
                raise Blocked(f"duplicate ZIP entries in {side} AAB")
            return not any(_is_signature_entry(n) for n in names if not n.endswith("/"))
    except BadZipFile:
        raise Blocked(f"invalid ZIP archive for {side} AAB") from None
    except OSError:
        raise Blocked(f"unreadable {side} AAB") from None


def diagnose_aabs(
    reference_aab,
    candidate_aab,
    *,
    reference_r8=None,
    candidate_r8=None,
    expected_package=None,
    expected_version_code=None,
    expected_version_name=None,
    expected_abis=None,
    allow_unsigned=False,
):
    """Collect all redacted static AAB parity diffs in one read-only pass (diagnostics only)."""
    expected_abi_set = normalize_expected_abis(expected_abis)
    validate_expected_identity(expected_package, expected_version_code, expected_version_name)
    ref_path, cand_path = Path(reference_aab), Path(candidate_aab)
    if not ref_path.is_file():
        raise Blocked("missing reference AAB")
    if not cand_path.is_file():
        raise Blocked("missing candidate AAB")

    findings = []
    notes = []
    both_unsigned = allow_unsigned and _is_unsigned_aab(ref_path, "reference") and _is_unsigned_aab(cand_path, "candidate")
    if both_unsigned:
        notes.append("both AABs are unsigned. Signing verification requires compare or gate with a pinned certificate fingerprint")
    else:
        for side, path in (("reference", ref_path), ("candidate", cand_path)):
            sig_issue = _check_signing_structure_only(path, side)
            if sig_issue:
                findings.append({"category": "signing_structure", "message": sig_issue})

    ref = inspect_aab(ref_path, "reference")
    cand = inspect_aab(cand_path, "candidate")
    findings.extend(
        _collect_aab_diffs(
            ref,
            cand,
            expected_package=expected_package,
            expected_version_code=expected_version_code,
            expected_version_name=expected_version_name,
            expected_abi_set=expected_abi_set,
            include_r8_meta=True,
            include_r8_map=True,
        )
    )

    if reference_r8 is not None or candidate_r8 is not None:
        if reference_r8 is None or candidate_r8 is None:
            raise Blocked("expected both reference_r8 and candidate_r8 directories when checking external R8 reports")

        def record(category, message):
            findings.append({"category": category, "message": message})

        _compare_r8_reports(ref, cand, reference_r8, candidate_r8, record)

    if ref["dependencies_metadata_only"] != cand["dependencies_metadata_only"]:
        notes.append(
            f"dependencies.pb metadata-only (non-digest) entries differ "
            f"(gradle={ref['dependencies_metadata_only']} tandoor={cand['dependencies_metadata_only']})"
        )

    return {
        "ok": not findings,
        "scope": "static-aab-diagnostics-only",
        "authorizes_qualification": False,
        "external_r8_checked": reference_r8 is not None,
        "findings": findings,
        "notes": notes,
        "summary": {
            "modules": len(ref["modules"]),
            "abis": sorted(ref["abis"]),
            "native_libraries": len(ref["native_hashes"]),
            "payload_entries": len(ref["payload_entries"]),
            "services": len(ref["services"]),
            "dex_version": ref["dex_version"],
            "gradle_dex_files": ref["dex_files"],
            "tandoor_dex_files": cand["dex_files"],
            "gradle_dex_class_defs": ref["dex_class_defs"],
            "tandoor_dex_class_defs": cand["dex_class_defs"],
            "gradle_r8_classes": len(ref["r8_classes"]),
            "tandoor_r8_classes": len(cand["r8_classes"]),
            "gradle_r8_kept_classes": len(ref["r8_kept_classes"]),
            "tandoor_r8_kept_classes": len(cand["r8_kept_classes"]),
            "gradle_r8_compose_entries": sum(ref["compose_map"].values()),
            "tandoor_r8_compose_entries": sum(cand["compose_map"].values()),
            "dependencies_with_digest": len(ref["dependencies_digest_libs"]),
            "gradle_dependencies_metadata_only": ref["dependencies_metadata_only"],
            "tandoor_dependencies_metadata_only": cand["dependencies_metadata_only"],
            "baseline_profile_present": ref["has_profile"],
            "debug_symbols": len(ref["debug_symbols"]),
        },
        "unverified_limits": list(UNVERIFIED_RUNTIME_LIMITS),
    }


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
    bundletool=None,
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

    # 3-5. Identity, manifest, resources, ABI, payload, services, profiles, dependencies, r8.json
    findings = _collect_aab_diffs(
        ref,
        cand,
        expected_package=expected_package,
        expected_version_code=expected_version_code,
        expected_version_name=expected_version_name,
        expected_abi_set=expected_abi_set,
        include_r8_meta=True,
        include_r8_map=False,
    )
    if findings:
        raise Blocked(findings[0]["message"])

    # 6. External R8 reports & embedded proguard.map parity
    def reject(category, message):
        raise Blocked(message)

    rules_count, seeds_count = _compare_r8_reports(ref, cand, reference_r8, candidate_r8, reject)

    r8_map_findings = _collect_aab_diffs(
        ref,
        cand,
        include_r8_meta=False,
        include_r8_map=True,
    )
    if r8_map_findings:
        raise Blocked(r8_map_findings[0]["message"])

    result = {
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
            "services": len(ref["services"]),
            "dex_version": ref["dex_version"],
            "gradle_dex_files": ref["dex_files"],
            "tandoor_dex_files": cand["dex_files"],
            "r8_rules": rules_count,
            "r8_mapped_classes": len(ref["r8_classes"]),
            "r8_kept_classes": len(ref["r8_kept_classes"]),
            "r8_compose_entries": sum(ref["compose_map"].values()),
            "r8_seeds": seeds_count,
            "dependencies_with_digest": len(ref["dependencies_digest_libs"]),
            "baseline_profile_present": ref["has_profile"],
            "debug_symbols": len(ref["debug_symbols"]),
        },
        "unverified_limits": list(UNVERIFIED_RUNTIME_LIMITS),
    }
    if bundletool is not None:
        from homesafe_splits import compare_splits

        result["checks"]["bundletool"] = compare_splits(
            ref_path, cand_path, bundletool=bundletool,
            expected_package=ref["identity"]["package"],
            expected_version_code=ref["identity"]["version_code"],
            expected_abis=ref["abis"], env=run_env,
        )
        result["unverified_limits"] = list(SPLIT_RUNTIME_LIMITS)
    return result


def sanitized_env(work, base_env=None):
    source_env = os.environ if base_env is None else base_env
    env = {
        k: source_env[k]
        for k in ("HOME", "PATH", "JAVA_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT", "LANG", "TMPDIR", "TANDOOR_CMDLINE_TOOLS")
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
        TANDOOR_STRICT_IMPORT="1",
        TANDOOR_STORE=str(work / "store"),
        TANDOOR_CACHE="off",
        ANDROID_USER_HOME=str(android_home),
        GRADLE_USER_HOME=str(work / "gradle-home"),
        GRADLE_OPTS="-Dorg.gradle.daemon=false",
    )
    return env


def _build_release_pair(source, work, *, variant, services, require_signed):
    if not variant or "debug" in variant.lower():
        raise Blocked("release qualification requires a non-debug variant")
    env = sanitized_env(work)
    project, reference = work / "project", work / "reference"
    checkout(Path(source), project, env, Path(services) if services is not None else None)
    shutil.copytree(project, reference, symlinks=True)

    tandoor(project, env, "import", variant, "--android-only")
    lock_file = project / "tandoor.lock"
    if (
        not (project / "tandoor.xdl").is_file()
        or not lock_file.is_file()
        or not (project / ".tandoor/gradle.json").is_file()
        or (project / ".tandoor/import-pending").exists()
    ):
        raise Blocked("import: missing generated files or pending import marker")
    lock_bytes = lock_file.read_bytes()
    if b"[import scope]\nandroid\n" not in lock_bytes:
        raise Blocked("import: missing android-only scope in tandoor.lock")

    tandoor(project, env, "check", variant, "--android-only", "--offline", "--model", ".tandoor/gradle.json")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("check: tandoor.lock changed")

    gradle_task = f":androidApp:bundle{variant[0].upper()}{variant[1:]}"
    run(reference, env, ["./gradlew", "--no-daemon", "--no-scan", "--no-build-cache", gradle_task], "Gradle bundle")
    aabs = sorted((reference / "androidApp/build/outputs/bundle" / variant).glob("*.aab"))
    if len(aabs) != 1:
        raise Blocked(f"expected one Gradle release AAB (found {len(aabs)})")

    report = tandoor(project, env, "build", variant, ":androidApp", "--bundle", "--once", "--locked")
    if not lock_file.is_file() or lock_file.read_bytes() != lock_bytes:
        raise Blocked("build: tandoor.lock changed")
    bundle_rel = report.get("bundle")
    if (not isinstance(report.get("signed"), bool) or (require_signed and not report["signed"])
            or not isinstance(bundle_rel, str)):
        raise Blocked("invalid Tandoor AAB output")
    try:
        candidate_aab = (project / bundle_rel).resolve(strict=True)
    except OSError:
        raise Blocked("invalid Tandoor AAB output") from None
    if not candidate_aab.is_file() or not candidate_aab.is_relative_to(project.resolve()):
        raise Blocked("invalid Tandoor AAB output")
    return aabs[0], candidate_aab, reference / "androidApp/build/outputs/mapping" / variant, candidate_aab.parent, env


def diagnose_source(
    source,
    work,
    *,
    variant="release",
    services=None,
    expected_package=None,
    expected_version_code=None,
    expected_version_name=None,
    expected_abis=None,
):
    """Clone committed HEAD, build release AABs with Gradle and Tandoor, and diagnose all static diffs."""
    expected_abi_set = normalize_expected_abis(expected_abis)
    validate_expected_identity(expected_package, expected_version_code, expected_version_name)
    ref_aab, cand_aab, ref_r8, cand_r8, _ = _build_release_pair(
        source, work, variant=variant, services=services, require_signed=False
    )
    return diagnose_aabs(
        ref_aab,
        cand_aab,
        reference_r8=ref_r8,
        candidate_r8=cand_r8,
        expected_package=expected_package,
        expected_version_code=expected_version_code,
        expected_version_name=expected_version_name,
        expected_abis=expected_abi_set,
        allow_unsigned=True,
    )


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

    ref_aab, cand_aab, ref_r8, cand_r8, env = _build_release_pair(
        source, work, variant=variant, services=services, require_signed=True
    )

    return qualify(
        ref_aab,
        cand_aab,
        expected_cert_sha256=expected_fp,
        reference_r8=ref_r8,
        candidate_r8=cand_r8,
        expected_package=expected_package,
        expected_version_code=expected_version_code,
        expected_version_name=expected_version_name,
        expected_abis=expected_abi_set,
        env=env,
    )


def _add_common_expected_args(parser):
    parser.add_argument("--expected-package", help="Optional expected Android release applicationId.")
    parser.add_argument("--expected-version-code", type=int, help="Optional expected Android versionCode.")
    parser.add_argument("--expected-version-name", help="Optional expected Android versionName.")
    parser.add_argument(
        "--expected-abis",
        help="Optional comma-separated exact list of expected ABIs (e.g. arm64-v8a,armeabi-v7a).",
    )
    parser.add_argument("--json", action="store_true", help="Emit structured JSON report.")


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
    _add_common_expected_args(parser)


def _format_human_summary(result):
    checks = result["checks"]
    lines = [
        "Strict release AAB static qualification passed",
        (
            f"Verified: identity=ok signing=pinned-non-debug modules={checks['modules']} "
            f"abis={','.join(checks['abis']) or 'none'} native_libs={checks['native_libraries']} "
            f"payload={checks['payload_entries']} services={checks['services']} "
            f"dex_ver={checks['dex_version']} "
            f"dex_files=(gradle={checks['gradle_dex_files']},tandoor={checks['tandoor_dex_files']}) "
            f"r8_rules={checks['r8_rules']} r8_classes={checks['r8_mapped_classes']} "
            f"r8_kept={checks['r8_kept_classes']} r8_compose={checks['r8_compose_entries']} "
            f"r8_seeds={checks['r8_seeds']} deps={checks['dependencies_with_digest']}"
        ),
    ]
    if "bundletool" in checks:
        splits = checks["bundletool"]
        lines.append(f"Local bundletool: device_specs={splits['devices']} matched_apk_pairs={splits['apks']}")
    lines.append("Unverified runtime limits:")
    lines.extend(f"- {limit}" for limit in result["unverified_limits"])
    return "\n".join(lines)


def _format_diagnostics_summary(result):
    summary = result["summary"]
    status = "no static AAB parity differences found" if result["ok"] else f"{len(result['findings'])} static AAB parity difference(s) found"
    lines = [
        f"Static release AAB diagnostics (not a qualification gate): {status}",
        (
            f"Summary: modules={summary['modules']} abis={','.join(summary['abis']) or 'none'} "
            f"native_libs={summary['native_libraries']} payload={summary['payload_entries']} "
            f"services={summary['services']} dex_ver={summary['dex_version']} "
            f"dex_files=(gradle={summary['gradle_dex_files']},tandoor={summary['tandoor_dex_files']}) "
            f"dex_classes=(gradle={summary['gradle_dex_class_defs']},tandoor={summary['tandoor_dex_class_defs']}) "
            f"r8_classes=(gradle={summary['gradle_r8_classes']},tandoor={summary['tandoor_r8_classes']}) "
            f"r8_kept=(gradle={summary['gradle_r8_kept_classes']},tandoor={summary['tandoor_r8_kept_classes']}) "
            f"r8_compose=(gradle={summary['gradle_r8_compose_entries']},tandoor={summary['tandoor_r8_compose_entries']}) "
            f"deps={summary['dependencies_with_digest']}"
        ),
    ]
    if result["findings"]:
        lines.append("Findings:")
        lines.extend(f"- [{item['category']}] {item['message']}" for item in result["findings"])
    if result["notes"]:
        lines.append("Notes:")
        lines.extend(f"- {note}" for note in result["notes"])
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    cmp_parser = subparsers.add_parser(
        "compare",
        help="Qualify a pre-built Tandoor release AAB against a Gradle reference release AAB.",
    )
    cmp_parser.add_argument("--reference", type=Path, required=True, help="Gradle reference release .aab")
    cmp_parser.add_argument("--candidate", type=Path, required=True, help="Tandoor candidate release .aab")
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
        help="Tandoor release app output directory (mapping.txt, r8/configuration.txt, optional r8/seeds.txt).",
    )
    cmp_parser.add_argument(
        "--bundletool", type=Path, metavar="JAR",
        help="After static checks, compare local device splits using pinned bundletool-all 1.18.3.",
    )
    _add_qualification_args(cmp_parser)

    diag_parser = subparsers.add_parser(
        "diagnose",
        help="Read-only static parity diagnostics on two AABs (reports all redacted diffs; does not qualify).",
    )
    diag_parser.add_argument("--reference", type=Path, required=True, help="Gradle reference release .aab")
    diag_parser.add_argument("--candidate", type=Path, required=True, help="Tandoor candidate release .aab")
    diag_parser.add_argument("--reference-r8", type=Path, help="Optional Gradle R8 mapping directory.")
    diag_parser.add_argument("--candidate-r8", type=Path, help="Optional Tandoor release module output directory.")
    _add_common_expected_args(diag_parser)

    diag_src_parser = subparsers.add_parser(
        "diagnose-source",
        help="Clone committed HEAD, build release AABs with Gradle and Tandoor, and diagnose static parity diffs (does not qualify).",
    )
    diag_src_parser.add_argument("source", type=Path, help="Trusted local Git checkout.")
    diag_src_parser.add_argument("--services", type=Path, help="Optional trusted local google-services.json.")
    diag_src_parser.add_argument("--variant", default="release", help="Release variant name (default: release).")
    _add_common_expected_args(diag_src_parser)

    gate_parser = subparsers.add_parser(
        "gate",
        help="Clone committed HEAD, run strict Android-only release import/check/build, and qualify the AAB.",
    )
    gate_parser.add_argument("source", type=Path, help="Trusted local Git checkout.")
    gate_parser.add_argument("--services", type=Path, help="Optional trusted local google-services.json.")
    gate_parser.add_argument("--variant", default="release", help="Release variant name (default: release).")
    _add_qualification_args(gate_parser)

    args = parser.parse_args(argv)
    is_diag = args.command in ("diagnose", "diagnose-source")
    scope = "static-aab-diagnostics-only" if is_diag else "static-aab-qualification"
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
                bundletool=args.bundletool,
            )
        elif args.command == "diagnose":
            result = diagnose_aabs(
                args.reference.resolve(),
                args.candidate.resolve(),
                reference_r8=args.reference_r8.resolve() if args.reference_r8 else None,
                candidate_r8=args.candidate_r8.resolve() if args.candidate_r8 else None,
                expected_package=args.expected_package,
                expected_version_code=args.expected_version_code,
                expected_version_name=args.expected_version_name,
                expected_abis=args.expected_abis,
            )
        elif args.command == "diagnose-source":
            services = args.services.resolve() if args.services else None
            with tempfile.TemporaryDirectory() as tmp:
                result = diagnose_source(
                    args.source.resolve(),
                    Path(tmp).resolve(),
                    variant=args.variant,
                    services=services,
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
                "scope": scope,
                "authorizes_qualification": False,
                "error": str(exc),
                "unverified_limits": list(UNVERIFIED_RUNTIME_LIMITS),
            }))
            sys.exit(1)
        sys.exit(f"Blocked: {exc}")
    except Exception as exc:
        if args.json:
            print(json.dumps({
                "ok": False,
                "scope": scope,
                "authorizes_qualification": False,
                "error": f"Release qualification failed ({type(exc).__name__})",
                "unverified_limits": list(UNVERIFIED_RUNTIME_LIMITS),
            }))
            sys.exit(1)
        sys.exit(f"Release qualification failed ({type(exc).__name__})")

    if is_diag:
        if args.json:
            print(json.dumps(result))
        else:
            print(_format_diagnostics_summary(result))
        if not result["ok"]:
            sys.exit(1)
        return

    if args.json:
        print(json.dumps(result))
    else:
        print(_format_human_summary(result))


if __name__ == "__main__":
    main()
