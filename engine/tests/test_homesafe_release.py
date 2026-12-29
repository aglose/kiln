"""Synthetic tests for strict private Android release AAB qualification.

Runs completely offline with no real project, JDK, Android SDK, or network.
"""
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import struct
from subprocess import CompletedProcess, run as subprocess_run
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
import warnings
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile, ZipInfo
import zlib

import homesafe
import homesafe_release as hr

ANDROID_NS = hr.ANDROID_NS
SYNTHETIC_FP = "0123456789abcdef" * 4
OTHER_FP = "fedcba9876543210" * 4
TSA_FP = "aaaaaaaaaaaaaaaa" * 4
CA_FP = "bbbbbbbbbbbbbbbb" * 4
JDK21_BENIGN_JARSIGNER = (
    "jar verified.\n\n"
    "Warning:\n"
    "The signer's certificate is self-signed.\n"
    "This jar contains signatures that do not include a timestamp. Without a timestamp, "
    "users may not be able to validate this jar after any of the signer certificates expire "
    "(as early as 2056-01-01).\n"
    "POSIX file permission and/or symlink attributes detected. These attributes are ignored "
    "when signing and are not protected by the signature.\n"
)


# ---- Minimal synthetic protobuf encoders for test fixtures ----

def _varint(val):
    if val < 0:
        val &= (1 << 64) - 1
    out = bytearray()
    while val > 0x7F:
        out.append((val & 0x7F) | 0x80)
        val >>= 7
    out.append(val)
    return bytes(out)


def _pb_varint(field, val):
    return _varint((field << 3) | 0) + _varint(val)


def _pb_bytes(field, data):
    if isinstance(data, str):
        data = data.encode("utf-8")
    return _varint((field << 3) | 2) + _varint(len(data)) + data


def _pb_source_pos(line):
    return _pb_varint(1, line) + _pb_varint(2, 1)


def _pb_prim_bool(flag):
    return _pb_bytes(7, _pb_varint(8, 1 if flag else 0))


def _pb_prim_int(val):
    return _pb_bytes(7, _pb_varint(6, val))


def _pb_attr(ns, name, value="", *, line=None, res_id=0, compiled=None):
    out = bytearray()
    if ns:
        out += _pb_bytes(1, ns)
    out += _pb_bytes(2, name)
    if value:
        out += _pb_bytes(3, value)
    if line is not None:
        out += _pb_bytes(4, _pb_source_pos(line))
    if res_id:
        out += _pb_varint(5, res_id)
    if compiled is not None:
        out += _pb_bytes(6, compiled)
    return bytes(out)


def _pb_xml_element(name, attrs=(), children=(), *, ns="", line=None):
    elem = bytearray()
    if ns:
        elem += _pb_bytes(2, ns)
    elem += _pb_bytes(3, name)
    for attr in attrs:
        elem += _pb_bytes(4, attr)
    for child in children:
        elem += _pb_bytes(5, child)
    node = _pb_bytes(1, bytes(elem))
    if line is not None:
        node += _pb_bytes(3, _pb_source_pos(line))
    return node


def make_manifest(
    *,
    package="org.example.release",
    version_code="42",
    version_name="2.1.0",
    min_sdk="26",
    target_sdk="36",
    debuggable=None,
    debuggable_compiled=None,
    test_only=None,
    launcher=".MainActivity",
    extra_permissions=(),
    application_name=None,
    extra_services=(),
    activity_aliases=(),
    line_offset=0,
):
    app_attrs = [_pb_attr(ANDROID_NS, "label", "Example", line=10 + line_offset)]
    if application_name is not None:
        app_attrs.append(_pb_attr(ANDROID_NS, "name", application_name))
    if debuggable is not None or debuggable_compiled is not None:
        app_attrs.append(
            _pb_attr(
                ANDROID_NS,
                "debuggable",
                "" if debuggable is None else debuggable,
                compiled=debuggable_compiled,
            )
        )
    if test_only is not None:
        app_attrs.append(_pb_attr(ANDROID_NS, "testOnly", test_only))

    app_children = []
    if launcher is not None:
        intent = _pb_xml_element(
            "intent-filter",
            children=[
                _pb_xml_element("action", attrs=[_pb_attr(ANDROID_NS, "name", hr.MAIN_ACTION)]),
                _pb_xml_element("category", attrs=[_pb_attr(ANDROID_NS, "name", hr.LAUNCHER_CATEGORY)]),
            ],
            line=15 + line_offset,
        )
        app_children.append(
            _pb_xml_element(
                "activity",
                attrs=[_pb_attr(ANDROID_NS, "name", launcher, line=12 + line_offset)],
                children=[intent],
                line=12 + line_offset,
            )
        )
    for svc_name in extra_services:
        app_children.append(_pb_xml_element("service", attrs=[_pb_attr(ANDROID_NS, "name", svc_name)]))
    for alias_name, target_activity in activity_aliases:
        app_children.append(
            _pb_xml_element(
                "activity-alias",
                attrs=[
                    _pb_attr(ANDROID_NS, "name", alias_name),
                    _pb_attr(ANDROID_NS, "targetActivity", target_activity),
                ],
            )
        )

    root_children = [
        _pb_xml_element(
            "uses-sdk",
            attrs=[
                _pb_attr(ANDROID_NS, "minSdkVersion", min_sdk, compiled=_pb_prim_int(int(min_sdk)) if min_sdk else None),
                _pb_attr(ANDROID_NS, "targetSdkVersion", target_sdk, compiled=_pb_prim_int(int(target_sdk)) if target_sdk else None),
            ],
            line=3 + line_offset,
        ),
        *(
            _pb_xml_element("uses-permission", attrs=[_pb_attr(ANDROID_NS, "name", perm)])
            for perm in extra_permissions
        ),
        _pb_xml_element("application", attrs=app_attrs, children=app_children, line=10 + line_offset),
    ]
    root_attrs = [
        _pb_attr("", "package", package, line=1 + line_offset),
    ]
    if version_code is not None:
        root_attrs.append(_pb_attr(ANDROID_NS, "versionCode", version_code, line=1 + line_offset))
    if version_name is not None:
        root_attrs.append(_pb_attr(ANDROID_NS, "versionName", version_name, line=1 + line_offset))
    return _pb_xml_element("manifest", attrs=root_attrs, children=root_children, line=1 + line_offset)


def _pb_res_ref(res_id, name, *, include_compile_flags=False):
    out = _pb_varint(2, res_id) + _pb_bytes(3, name)
    if include_compile_flags:
        out += _pb_varint(6, 0xFFFF) + _pb_varint(7, 1)
    return out


def _pb_res_entry(entry_id, name, value_bytes, *, include_source=False):
    # EntryId with id=0 omits scalar 0 in proto3 (empty bytes) to test proto3 default handling.
    eid = _pb_varint(1, entry_id) if entry_id else b""
    val = bytearray()
    if include_source:
        val += _pb_bytes(1, _pb_varint(1, 0) + _pb_varint(2, 12))
        val += _pb_bytes(2, "synthetic comment")
    val += value_bytes
    vis = _pb_varint(1, 2) + (_pb_bytes(2, _pb_varint(1, 0)) if include_source else b"")
    cval = _pb_bytes(1, b"") + _pb_bytes(2, bytes(val))
    return _pb_bytes(1, eid) + _pb_bytes(2, name) + _pb_bytes(3, vis) + _pb_bytes(6, cval)


def _pb_res_string_val(text):
    # Value.item (4) -> Item.str (3) -> String.value (1)
    return _pb_bytes(4, _pb_bytes(3, _pb_bytes(1, text)))


def _pb_res_ref_val(res_id, name, *, include_compile_flags=False):
    # Value.item (4) -> Item.ref (1) -> Reference
    return _pb_bytes(4, _pb_bytes(1, _pb_res_ref(res_id, name, include_compile_flags=include_compile_flags)))


def _pb_res_attr_val(symbols, *, include_source=False, include_compile_flags=False):
    # Value.compound_value (5) -> CompoundValue.attr (1) -> Attribute.symbol (4)
    attr = bytearray(_pb_varint(1, 0x00010000))
    for sym_id, sym_name, sym_val in symbols:
        sym = bytearray()
        if include_source:
            sym += _pb_bytes(1, _pb_varint(1, 0))
        sym += _pb_bytes(3, _pb_res_ref(sym_id, sym_name, include_compile_flags=include_compile_flags))
        sym += _pb_varint(4, sym_val)
        attr += _pb_bytes(4, bytes(sym))
    return _pb_bytes(5, _pb_bytes(1, bytes(attr)))


def make_resources_pb(packages=(("org.example.release", 0x7F),), *, types_by_pkg=None, include_source_pool=False):
    out = bytearray()
    if include_source_pool:
        out += _pb_bytes(1, b"synthetic-source-pool")
    for pkg_name, pkg_id in packages:
        pkg = bytearray(_pb_bytes(1, _pb_varint(1, pkg_id)) + _pb_bytes(2, pkg_name))
        for type_id, type_name, entry_list in (types_by_pkg or {}).get(pkg_name, ()):
            t_msg = bytearray(_pb_bytes(1, _pb_varint(1, type_id)) + _pb_bytes(2, type_name))
            for entry_bytes in entry_list:
                t_msg += _pb_bytes(3, entry_bytes)
            pkg += _pb_bytes(3, bytes(t_msg))
        out += _pb_bytes(2, bytes(pkg))
    return bytes(out)


def make_dependencies_pb(digest_libs=None, *, metadata_only=()):
    out = bytearray()
    libs = (
        (("org.example.lib", "core", "1.0.0", hashlib.sha256(b"core-1.0.0").digest()),)
        if digest_libs is None
        else digest_libs
    )
    for group, artifact, version, sha256_bytes in libs:
        maven = _pb_bytes(1, group) + _pb_bytes(2, artifact) + _pb_bytes(5, version)
        dig = _pb_bytes(1, sha256_bytes)
        out += _pb_bytes(1, _pb_bytes(1, maven) + _pb_bytes(2, dig))
    for group, artifact, version in metadata_only:
        maven = _pb_bytes(1, group) + _pb_bytes(2, artifact) + _pb_bytes(5, version)
        out += _pb_bytes(1, _pb_bytes(1, maven))
    return bytes(out)


def make_bundle_config(
    *,
    bundletool_ver="1.18.3",
    splits=((1, False), (2, False), (3, False)),
    uncompress_native=True,
    alignment=2,
    archive=True,
    globs=("**.[dD][aA][tT]",),
):
    bt = _pb_bytes(2, bundletool_ver)
    sc = b"".join(_pb_bytes(1, _pb_varint(1, d) + (_pb_varint(2, 1) if neg else b"")) for d, neg in splits)
    nat = (_pb_varint(1, 1) if uncompress_native else b"") + _pb_varint(2, alignment)
    arch = _pb_varint(1, 1) if archive else b""
    opt = _pb_bytes(1, sc) + _pb_bytes(2, nat) + _pb_bytes(6, arch)
    comp = b"".join(_pb_bytes(1, g) for g in globs)
    return _pb_bytes(1, bt) + _pb_bytes(2, opt) + _pb_bytes(3, comp)


def make_native_pb(abi_names=("arm64-v8a", "armeabi-v7a")):
    name_to_enum = {v: k for k, v in hr.ABI_ENUM_TO_NAME.items()}
    out = bytearray()
    for abi in abi_names:
        targeting = _pb_bytes(1, _pb_varint(1, name_to_enum[abi]))
        entry = _pb_bytes(1, f"lib/{abi}") + _pb_bytes(2, targeting)
        out += _pb_bytes(1, entry)
    return bytes(out)


def make_assets_pb(dirs=("assets/config",)):
    return b"".join(_pb_bytes(1, _pb_bytes(1, d)) for d in dirs)


def make_dex(
    version=b"039",
    classes=("org.example.release.MainActivity", "a.b"),
    *,
    method_ids_size=12,
    extra_bytes=b"",
):
    descriptors = [f"L{cls.replace('.', '/')};".encode("utf-8") for cls in classes]
    n = len(descriptors)
    string_ids_off = 0x70
    type_ids_off = string_ids_off + n * 4
    class_defs_off = type_ids_off + n * 4
    data_off = class_defs_off + n * 32

    string_data = bytearray()
    str_offsets = []
    for desc in descriptors:
        str_offsets.append(data_off + len(string_data))
        string_data += _varint(len(desc)) + desc + b"\0"

    total_size = data_off + len(string_data) + len(extra_bytes)
    buf = bytearray(total_size)
    buf[0:8] = b"dex\n" + version + b"\0"
    struct.pack_into("<II", buf, 32, total_size, 0x70)
    struct.pack_into("<IIII", buf, 56, n, string_ids_off, n, type_ids_off)
    struct.pack_into("<I", buf, 88, method_ids_size)
    struct.pack_into("<II", buf, 96, n, class_defs_off)
    for idx, str_off in enumerate(str_offsets):
        struct.pack_into("<I", buf, string_ids_off + idx * 4, str_off)
        struct.pack_into("<I", buf, type_ids_off + idx * 4, idx)
        struct.pack_into("<I", buf, class_defs_off + idx * 32, idx)
    buf[data_off:data_off + len(string_data)] = string_data
    if extra_bytes:
        buf[data_off + len(string_data):] = extra_bytes
    return bytes(buf)


def make_baseline_profile(dex_files):
    body = bytearray()
    base_dex = sorted((k[len("base/dex/"):], v) for k, v in dex_files.items() if k.startswith("base/dex/"))
    for dex_name, dex_bytes in base_dex:
        name_bytes = dex_name.encode("utf-8")
        method_ids_size, = struct.unpack_from("<I", dex_bytes, 88) if len(dex_bytes) >= 92 else (0,)
        crc = zlib.crc32(dex_bytes) & 0xFFFFFFFF
        body += struct.pack("<HHIII", len(name_bytes), 0, 0, crc, method_ids_size)
        body += name_bytes
    compressed = zlib.compress(bytes(body))
    return b"pro\x00010\x00" + struct.pack("<BII", len(base_dex), len(body), len(compressed)) + compressed


def make_baseline_profile_meta(num_dex):
    body = b"\x00" * max(1, num_dex * 4)
    compressed = zlib.compress(body)
    return b"prm\x00002\x00" + struct.pack("<HII", num_dex, len(body), len(compressed)) + compressed


def make_manifest_mf(entries, *, omit=(), weak_only=()):
    lines = ["Manifest-Version: 1.0", "Created-By: Synthetic", ""]
    for name in sorted(entries):
        if name in omit:
            continue
        # Test RFC 72-byte line wrapping on long names
        header = f"Name: {name}"
        if len(header) > 70:
            lines.append(header[:70])
            rest = header[70:]
            while rest:
                lines.append(" " + rest[:69])
                rest = rest[69:]
        else:
            lines.append(header)
        if name in weak_only:
            lines.append("SHA1-Digest: AAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        else:
            lines.append("SHA-256-Digest: " + hashlib.sha256(entries[name]).hexdigest()[:44])
        lines.append("")
    return ("\r\n".join(lines) + "\r\n").encode("utf-8")


def format_colon_fp(hex64):
    pairs = [hex64[i:i + 2].upper() for i in range(0, 64, 2)]
    return ":".join(pairs)


def keytool_output(fp=SYNTHETIC_FP, *, owner="CN=Release Upload, O=Example, C=US", include_chain=False, include_tsa=False):
    parts = [
        "Signer #1:",
        "",
        "Signature:",
        "",
        f"Owner: {owner}",
        f"Issuer: {owner}",
        "Serial number: 1234",
        "Certificate fingerprints:",
        f"\t SHA256: {format_colon_fp(fp)}",
        "Signature algorithm name: SHA256withRSA",
    ]
    if include_chain:
        parts.extend([
            "",
            "Certificate[2]:",
            "Owner: CN=Android Debug, O=Android, C=US",
            "Certificate fingerprints:",
            f"\t SHA256: {format_colon_fp(CA_FP)}",
        ])
    if include_tsa:
        parts.extend([
            "",
            "Timestamp:",
            "Owner: CN=Timestamp Authority",
            "Certificate fingerprints:",
            f"\t SHA256: {format_colon_fp(TSA_FP)}",
        ])
    return "\n".join(parts) + "\n"


def default_r8_json(*, dex_files=None, startup_opt=None, resource_opt=None, **overrides):
    data = {
        "version": "9.6.0-alpha16",
        "options": {
            "minApiLevel": "26",
            "isDebugModeEnabled": False,
            "isShrinkingEnabled": True,
            "isObfuscationEnabled": True,
            "isOptimizationsEnabled": True,
            "isAccessModificationEnabled": True,
            "isProGuardCompatibilityModeEnabled": False,
            "isRepackageClassesEnabled": True,
            "isFlattenPackageHierarchyEnabled": False,
            "isProtoLiteOptimizationEnabled": False,
            "keepAttributes": {
                "isSignatureKept": True,
                "isSourceFileKept": False,
            },
        },
        "resourceOptimization": (
            {"isOptimizedShrinkingEnabled": True} if resource_opt is None else resource_opt
        ),
    }
    if startup_opt is not None:
        data["startupOptimization"] = startup_opt
    if dex_files is not None:
        entries = []
        for idx, (_name, raw) in enumerate(sorted(dex_files.items())):
            entries.append({
                "checksum": hashlib.sha256(raw).hexdigest(),
                "sizeInBytes": len(raw),
                "startup": bool(startup_opt and startup_opt.get("isDexLayoutOptimizationEnabled") and idx == 0),
            })
        data["dexFiles"] = entries
    if "version" in overrides:
        data["version"] = overrides.pop("version")
    data["options"].update(overrides)
    return json.dumps(data).encode("utf-8")


DEFAULT_MAPPING = (
    "# compiler: R8\n"
    "org.example.release.MainActivity -> org.example.release.MainActivity:\n"
    "org.example.release.Repo -> a.b:\n"
    "ComposeStackTrace -> $$compose:\n"
    "    1:1:void ScreenKt.Home():14:14 -> m$100\n"
)

DEFAULT_CONFIG = (
    "# checkout /tmp/a\n"
    "-keep class org.example.release.MainActivity {\n"
    "  public void onCreate(android.os.Bundle);\n"
    "}\n"
    "-dontwarn javax.annotation.**\n"
)

DEFAULT_SEEDS = "org.example.release.MainActivity\norg.example.release.MainActivity: void onCreate(android.os.Bundle)\n"


def build_aab(
    path,
    *,
    manifest=None,
    resources_pb=None,
    bundle_config=None,
    dex_files=None,
    abis=("arm64-v8a", "armeabi-v7a"),
    native_so_bytes=b"ELF-synthetic",
    include_native_pb=True,
    native_pb_bytes=None,
    assets=None,
    include_assets_pb=True,
    res_entries=None,
    root_entries=None,
    r8_json_bytes=None,
    include_r8_json=True,
    include_d8_json=False,
    proguard_map_bytes=None,
    include_proguard_map=True,
    include_profile=True,
    profile_bytes=None,
    profile_meta_bytes=None,
    include_app_metadata=True,
    app_metadata_bytes=b"appMetadataVersion=1.1\nandroidGradlePluginVersion=9.3.2\n",
    include_dependencies=True,
    dependencies_bytes=None,
    debug_symbols=None,
    sig_alias="UPLOAD",
    include_sig=True,
    extra_entries=None,
    stored_entries=(),
    omit_from_manifest=(),
    weak_manifest_entries=(),
    duplicate_entry=None,
):
    resolved_dex = dex_files or {"base/dex/classes.dex": make_dex()}
    entries = {
        "BundleConfig.pb": make_bundle_config() if bundle_config is None else bundle_config,
        "base/manifest/AndroidManifest.xml": make_manifest() if manifest is None else manifest,
        "base/resources.pb": make_resources_pb() if resources_pb is None else resources_pb,
    }
    for dex_name, dex_data in resolved_dex.items():
        entries[dex_name] = dex_data
    for abi in abis:
        data = native_so_bytes[abi] if isinstance(native_so_bytes, dict) else native_so_bytes
        entries[f"base/lib/{abi}/libcore.so"] = data
    if abis and include_native_pb:
        entries["base/native.pb"] = make_native_pb(abis) if native_pb_bytes is None else native_pb_bytes
    elif native_pb_bytes is not None:
        entries["base/native.pb"] = native_pb_bytes

    asset_map = {"base/assets/config/flags.json": b'{"v":1}'} if assets is None else assets
    entries.update(asset_map)
    if asset_map and include_assets_pb:
        asset_dirs = sorted({k[len("base/"):].rsplit("/", 1)[0] for k in asset_map})
        entries["base/assets.pb"] = make_assets_pb(asset_dirs)

    res_map = {"base/res/layout/main.xml": _pb_xml_element("LinearLayout", line=5)} if res_entries is None else res_entries
    entries.update(res_map)

    root_map = {"base/root/META-INF/example.version": b"1.0.0\n"} if root_entries is None else root_entries
    entries.update(root_map)

    if include_r8_json:
        entries[hr.R8_METADATA_ENTRY] = (
            default_r8_json(dex_files=resolved_dex) if r8_json_bytes is None else r8_json_bytes
        )
    if include_d8_json:
        entries[hr.D8_METADATA_ENTRY] = b'{"version":"8.9.35"}'
    if include_proguard_map:
        entries[hr.PROGUARD_MAP_ENTRY] = (
            DEFAULT_MAPPING.encode("utf-8") if proguard_map_bytes is None else proguard_map_bytes
        )
    if include_profile:
        base_dex_only = {k: v for k, v in resolved_dex.items() if k.startswith("base/dex/")}
        entries[hr.PROFILE_ENTRY] = (
            make_baseline_profile(base_dex_only) if profile_bytes is None else profile_bytes
        )
        entries[hr.PROFILE_META_ENTRY] = (
            make_baseline_profile_meta(len(base_dex_only)) if profile_meta_bytes is None else profile_meta_bytes
        )
    if include_app_metadata:
        entries[hr.APP_METADATA_ENTRY] = app_metadata_bytes
    if include_dependencies:
        entries[hr.DEPENDENCIES_ENTRY] = (
            make_dependencies_pb() if dependencies_bytes is None else dependencies_bytes
        )
    if debug_symbols:
        for rel, data in debug_symbols.items():
            entries[hr.DEBUG_SYMBOLS_PREFIX + rel] = data
    if extra_entries:
        entries.update(extra_entries)

    stored_set = set(stored_entries)
    with ZipFile(path, "w", compression=ZIP_DEFLATED) as archive:
        if include_sig:
            archive.writestr("META-INF/MANIFEST.MF", make_manifest_mf(entries, omit=omit_from_manifest, weak_only=weak_manifest_entries))
            archive.writestr(f"META-INF/{sig_alias}.SF", b"Signature-Version: 1.0\r\n")
            archive.writestr(f"META-INF/{sig_alias}.RSA", b"PKCS7-SYNTHETIC")
        for name, data in sorted(entries.items()):
            if name in stored_set:
                info = ZipInfo(name)
                info.compress_type = ZIP_STORED
                archive.writestr(info, data)
            else:
                archive.writestr(name, data)
        if duplicate_entry is not None:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                archive.writestr(duplicate_entry, b"dup")


def write_r8_dir(directory, *, mapping=DEFAULT_MAPPING, config=DEFAULT_CONFIG, seeds=DEFAULT_SEEDS, tandoor_layout=False):
    directory.mkdir(parents=True, exist_ok=True)
    if mapping is not None:
        (directory / "mapping.txt").write_bytes(mapping.encode("utf-8") if isinstance(mapping, str) else mapping)
    sub = directory / "r8" if tandoor_layout else directory
    sub.mkdir(parents=True, exist_ok=True)
    if config is not None:
        (sub / "configuration.txt").write_text(config, encoding="utf-8")
    if seeds is not None:
        (sub / "seeds.txt").write_text(seeds, encoding="utf-8")


class ReleaseQualificationTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.ref_aab = self.root / "gradle-release.aab"
        self.cand_aab = self.root / "tandoor-release.aab"
        self.ref_r8 = self.root / "gradle-r8"
        self.cand_r8 = self.root / "tandoor-r8"
        self.env = {"JAVA_HOME": "/fake-jdk", "PATH": os.environ.get("PATH", "")}

    def _make_matching_pair(self, **overrides):
        ref_opts = dict(overrides.pop("ref", {}))
        cand_opts = dict(overrides.pop("cand", {}))
        ref_map = ref_opts.pop("r8_dir_mapping", DEFAULT_MAPPING)
        cand_map = cand_opts.pop("r8_dir_mapping", DEFAULT_MAPPING.replace(" -> a.b:", " -> z.b:"))
        ref_cfg = ref_opts.pop("r8_dir_config", DEFAULT_CONFIG)
        cand_cfg = cand_opts.pop(
            "r8_dir_config",
            "# checkout /tmp/b\n-keep class org.example.release.MainActivity { public void onCreate(android.os.Bundle); }\n-dontwarn javax.annotation.**\n",
        )
        ref_seeds = ref_opts.pop("r8_dir_seeds", DEFAULT_SEEDS)
        cand_seeds = cand_opts.pop("r8_dir_seeds", DEFAULT_SEEDS)

        ref_aab_opts = {
            "dex_files": {
                "base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity",)),
                "base/dex/classes2.dex": make_dex(classes=("a.b",)),
            },
            "manifest": make_manifest(line_offset=1),
            "res_entries": {"base/res/layout/main.xml": _pb_xml_element("LinearLayout", line=2)},
            "bundle_config": make_bundle_config(bundletool_ver="1.18.2"),
            "proguard_map_bytes": DEFAULT_MAPPING.encode("utf-8"),
            **overrides,
            **ref_opts,
        }
        cand_aab_opts = {
            "dex_files": {"base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "z.b"))},
            "manifest": make_manifest(line_offset=99),
            "res_entries": {"base/res/layout/main.xml": _pb_xml_element("LinearLayout", line=40)},
            "bundle_config": make_bundle_config(bundletool_ver="1.18.3"),
            "proguard_map_bytes": DEFAULT_MAPPING.replace(" -> a.b:", " -> z.b:").encode("utf-8"),
            **overrides,
            **cand_opts,
        }
        build_aab(self.ref_aab, **ref_aab_opts)
        build_aab(self.cand_aab, **cand_aab_opts)
        write_r8_dir(self.ref_r8, mapping=ref_map, config=ref_cfg, seeds=ref_seeds, tandoor_layout=False)
        write_r8_dir(self.cand_r8, mapping=cand_map, config=cand_cfg, seeds=cand_seeds, tandoor_layout=True)

    def _mock_jdk(self, *, jarsigner_ref=JDK21_BENIGN_JARSIGNER, jarsigner_cand=JDK21_BENIGN_JARSIGNER,
                  keytool_ref=None, keytool_cand=None):
        kt_ref = keytool_output(SYNTHETIC_FP, include_chain=True, include_tsa=True) if keytool_ref is None else keytool_ref
        kt_cand = keytool_output(SYNTHETIC_FP) if keytool_cand is None else keytool_cand

        def fake_run(root, env, args, stage):
            if stage in ("reference jarsigner", "candidate jarsigner"):
                # Non-verbose jarsigner prevents entry names from contaminating warning checks.
                self.assertNotIn("-verbose", args)
            if stage == "reference jarsigner":
                if isinstance(jarsigner_ref, Exception):
                    raise jarsigner_ref
                return jarsigner_ref.encode("utf-8")
            if stage == "candidate jarsigner":
                if isinstance(jarsigner_cand, Exception):
                    raise jarsigner_cand
                return jarsigner_cand.encode("utf-8")
            if stage == "reference keytool":
                if isinstance(kt_ref, Exception):
                    raise kt_ref
                return kt_ref.encode("utf-8")
            if stage == "candidate keytool":
                if isinstance(kt_cand, Exception):
                    raise kt_cand
                return kt_cand.encode("utf-8")
            raise AssertionError(f"Unexpected tool call: {stage}")

        return patch.object(hr, "run", side_effect=fake_run)

    def test_matching_release_pair_passes_and_reports_unverified_limits(self):
        self._make_matching_pair(
            debug_symbols={"arm64-v8a/libcore.so.sym": b"SYM"},
            extra_entries={
                "base/res/drawable/ic_disabled.xml": _pb_xml_element("vector", line=1),
                "base/assets/config/not_signed_in.json": b"{}",
            },
        )
        fp_file = self.root / "expected.sha256"
        fp_file.write_text(f"SHA256: {format_colon_fp(SYNTHETIC_FP)}\n", encoding="utf-8")
        with self._mock_jdk():
            result = hr.qualify(
                self.ref_aab,
                self.cand_aab,
                expected_cert_sha256_file=fp_file,
                reference_r8=self.ref_r8,
                candidate_r8=self.cand_r8,
                expected_package="org.example.release",
                expected_version_code=42,
                expected_version_name="2.1.0",
                expected_abis="armeabi-v7a,arm64-v8a",
                env=self.env,
            )
        self.assertTrue(result["ok"])
        self.assertEqual(result["scope"], "static-aab-qualification")
        checks = result["checks"]
        self.assertEqual(checks["abis"], ["arm64-v8a", "armeabi-v7a"])
        self.assertEqual(checks["gradle_dex_files"], 2)
        self.assertEqual(checks["tandoor_dex_files"], 1)
        self.assertEqual(checks["r8_rules"], 2)
        self.assertEqual(checks["r8_mapped_classes"], 3)
        self.assertEqual(checks["r8_compose_entries"], 1)
        self.assertEqual(checks["r8_seeds"], 2)
        self.assertEqual(checks["debug_symbols"], 1)
        self.assertEqual(result["unverified_limits"], list(hr.UNVERIFIED_RUNTIME_LIMITS))
        self.assertTrue(any("runtime" in item.lower() for item in result["unverified_limits"]))
        self.assertTrue(any("play" in item.lower() for item in result["unverified_limits"]))

    def test_bundletool_waits_for_r8(self):
        self._make_matching_pair(cand={"r8_dir_mapping": "incorrect mapping"})
        with self._mock_jdk(), patch("homesafe_splits.compare_splits") as probe:
            with self.assertRaisesRegex(hr.Blocked, "candidate R8 mapping.txt"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env,
                           bundletool=self.root / "bundletool.jar")
            probe.assert_not_called()

    def test_signing_fail_closed_fingerprint_debug_cert_and_jarsigner(self):
        self._make_matching_pair()

        # Missing or invalid expected fingerprint fails closed before running tools.
        with self.assertRaisesRegex(hr.Blocked, "expected exactly one"):
            hr.qualify(self.ref_aab, self.cand_aab, reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        with self.assertRaisesRegex(hr.Blocked, "invalid expected signing certificate"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256="not-hex", reference_r8=self.ref_r8,
                       candidate_r8=self.cand_r8, env=self.env)

        # Missing JAVA_HOME fails closed.
        with self.assertRaisesRegex(hr.Blocked, "JAVA_HOME"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env={})

        # Candidate signed with wrong key fails closed and never leaks fingerprint or DN.
        with self._mock_jdk(keytool_cand=keytool_output(OTHER_FP, owner="CN=PrivateSecretOrg")):
            with self.assertRaises(hr.Blocked) as ctx:
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertIn("candidate AAB signing certificate fingerprint does not match expected", str(ctx.exception))
        self.assertNotIn(OTHER_FP, str(ctx.exception))
        self.assertNotIn("PrivateSecretOrg", str(ctx.exception))

        # Android debug certificate is rejected for the right reason even with
        # benign JDK 21 self-signed/no-timestamp warnings and matching or mismatched fp.
        debug_kt = keytool_output(SYNTHETIC_FP, owner="CN=Android Debug, O=Android, C=US")
        with self._mock_jdk(keytool_ref=debug_kt):
            with self.assertRaisesRegex(hr.Blocked, "reference AAB is signed with Android debug certificate"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        with self._mock_jdk(keytool_ref=keytool_output(OTHER_FP, owner="CN=Android Debug, O=Android, C=US")):
            with self.assertRaisesRegex(hr.Blocked, "reference AAB is signed with Android debug certificate"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # A project-specific debug key must fail even if pinned by mistake.
        with self._mock_jdk(keytool_ref=keytool_output(SYNTHETIC_FP, owner="CN=Sample Debug, O=Sample")):
            with self.assertRaisesRegex(hr.Blocked, "signed with Android debug certificate"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(hr.parse_keytool_signers(keytool_output(SYNTHETIC_FP, owner="CN=Release, O=Debug")),
                         [(SYNTHETIC_FP, False)])

        # Multiple signers fail closed.
        two_signers = keytool_output(SYNTHETIC_FP) + "\n" + keytool_output(OTHER_FP).replace("Signer #1:", "Signer #2:")
        with self._mock_jdk(keytool_cand=two_signers):
            with self.assertRaisesRegex(hr.Blocked, r"exactly one signer \(found 2\)"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Actionable jarsigner policy violations fail closed.
        for bad_out, needle in (
            ("jar is unsigned.\n", "failed jarsigner"),
            ("jar verified.\nWarning:\nThis jar contains unsigned entries which have not been integrity-checked.\n", "unsigned entries"),
            ("jar verified.\nWarning:\nThe jar will be treated as unsigned, because it is signed with a weak algorithm that is now disabled.\n", "treated as unsigned"),
            ("jar verified.\nWarning:\nThe SHA1 digest algorithm is considered a security risk.\n", "weak algorithm"),
            ("jar verified.\nWarning:\nThe signer's certificate has expired.\n", "expired certificate"),
            ("jar verified.\nWarning:\nThe signer's certificate is not yet valid.\n", "not yet valid certificate"),
            ("jar verified.\nWarning:\nThe signer's certificate has been revoked.\n", "revoked certificate"),
        ):
            with self.subTest(bad_out=needle), self._mock_jdk(jarsigner_cand=bad_out):
                with self.assertRaisesRegex(hr.Blocked, needle):
                    hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                               reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Unsigned AAB / partial manifest / weak manifest digest fail closed.
        self._make_matching_pair(cand={"include_sig": False})
        with self._mock_jdk():
            with self.assertRaisesRegex(hr.Blocked, "missing META-INF/MANIFEST.MF"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        self._make_matching_pair(cand={"omit_from_manifest": ("base/assets/config/flags.json",)})
        with self._mock_jdk():
            with self.assertRaisesRegex(hr.Blocked, r"unsigned manifest entries in candidate AAB \(count=1\)"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        self._make_matching_pair(cand={"weak_manifest_entries": ("base/assets/config/flags.json",)})
        with self._mock_jdk():
            with self.assertRaisesRegex(hr.Blocked, r"weak or missing strong digest.*count=1"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

    def test_identity_and_release_manifest_checks_fail_closed(self):
        # .debug package suffix rejected
        self._make_matching_pair(manifest=make_manifest(package="org.example.app.debug"))
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"\.debug package suffix"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # android:debuggable=true (string and compiled primitive) rejected
        for opts in ({"debuggable": "true"}, {"debuggable_compiled": _pb_prim_bool(True)}):
            self._make_matching_pair(cand={"manifest": make_manifest(**opts)})
            with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "android:debuggable=true"):
                hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                           reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # android:testOnly=true rejected
        self._make_matching_pair(cand={"manifest": make_manifest(test_only="true")})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "android:testOnly=true"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Missing launcher rejected
        self._make_matching_pair(cand={"manifest": make_manifest(launcher=None)})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "missing launchable activity"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Identity mismatch reports fixed field names and never leaks private package name
        self._make_matching_pair(
            ref={
                "manifest": make_manifest(package="org.private.alpha", version_code="42", version_name="2.0"),
                "dex_files": {"base/dex/classes.dex": make_dex(classes=("org.private.alpha.MainActivity", "a.b"))},
            },
            cand={
                "manifest": make_manifest(package="org.private.beta", version_code="43", version_name="2.1"),
                "dex_files": {"base/dex/classes.dex": make_dex(classes=("org.private.beta.MainActivity", "z.b"))},
            },
        )
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertIn("package, version_code, version_name", str(ctx.exception))
        self.assertNotIn("private", str(ctx.exception))

        # Expected package / version mismatch
        self._make_matching_pair()
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "does not match expected package"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8,
                       expected_package="org.example.other", env=self.env)

        # Extra permission in manifest caught by full normalized manifest tree check
        self._make_matching_pair(cand={"manifest": make_manifest(extra_permissions=("android.permission.CAMERA",))})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "decoded manifest differs"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Resource package table diff and BundleConfig diff
        self._make_matching_pair(cand={"resources_pb": make_resources_pb((("org.example.other", 0x7F),))})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "resource package table differs"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        self._make_matching_pair(cand={"bundle_config": make_bundle_config(alignment=1)})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "BundleConfig.pb semantics differ"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Truncated protobuf fails closed with Blocked
        self._make_matching_pair(cand={"manifest": b"\x0a\x99"})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "protobuf"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

    def test_payload_abi_dex_and_metadata_checks_fail_closed(self):
        # ABI mismatch between Gradle and Tandoor
        self._make_matching_pair(cand={"abis": ("arm64-v8a",)})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"ABIs differ.*armeabi-v7a"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # ABI mismatch against expected ABIs
        self._make_matching_pair()
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "ABIs do not match expected"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8,
                       expected_abis="arm64-v8a", env=self.env)

        # Native library byte difference
        self._make_matching_pair(cand={"native_so_bytes": {"arm64-v8a": b"ELF-changed", "armeabi-v7a": b"ELF-synthetic"}})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"native library payload differs \(count=1\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Missing native.pb when lib/ exists
        self._make_matching_pair(cand={"include_native_pb": False})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "missing native.pb"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # native.pb ABI mismatch with actual lib/ directory
        self._make_matching_pair(cand={"native_pb_bytes": make_native_pb(("arm64-v8a",))})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "native.pb does not match"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # DEX version mismatch and corrupted DEX header
        self._make_matching_pair(cand={"dex_files": {"base/dex/classes.dex": make_dex(version=b"040")}})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "DEX version differs"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        self._make_matching_pair(cand={"dex_files": {"base/dex/classes.dex": b"not-a-dex"}})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "invalid DEX header"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Payload inventory & content diff (redacted buckets, never leaks private filenames)
        self._make_matching_pair(cand={"assets": {"base/assets/config/flags.json": b'{"v":1}',
                                                  "base/assets/config/secret_name.bin": b"x"}})
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertIn("payload inventory differs", str(ctx.exception))
        self.assertIn("'assets': 1", str(ctx.exception))
        self.assertNotIn("secret_name", str(ctx.exception))

        # Proto XML res/ semantic difference is detected even when line numbers are stripped
        self._make_matching_pair(cand={"res_entries": {"base/res/layout/main.xml": _pb_xml_element("FrameLayout", line=2)}})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"payload differs.*'res': 1"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Baseline profile header check & presence parity
        self._make_matching_pair(cand={"profile_bytes": b"bad-magic"})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "invalid baseline profile header"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Duplicate ZIP entry rejected
        self._make_matching_pair(cand={"duplicate_entry": "base/root/META-INF/example.version"})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "duplicate ZIP entries"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

    def test_r8_evidence_checks_fail_closed_and_redact_classes(self):
        # d8.json instead of r8.json rejected
        self._make_matching_pair(cand={"include_r8_json": False, "include_d8_json": True})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "contains d8.json"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # r8.json shrinking disabled or debug mode enabled rejected
        self._make_matching_pair(cand={"r8_json_bytes": default_r8_json(isShrinkingEnabled=False)})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "shrinking enabled"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        self._make_matching_pair(cand={"r8_json_bytes": default_r8_json(isDebugModeEnabled=True)})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "debug mode enabled"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 version mismatch rejected
        self._make_matching_pair(cand={"r8_json_bytes": default_r8_json(version="8.8.0")})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"R8 build metadata differs \(version\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # External mapping.txt must match embedded proguard.map byte-for-byte
        self._make_matching_pair(cand={"r8_dir_mapping": DEFAULT_MAPPING + "org.example.Stale -> q:\n"})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "candidate R8 mapping.txt does not match"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 configuration rule diff fails closed
        self._make_matching_pair(cand={"r8_dir_config": "-keep class org.example.release.MainActivity { *; }\n"})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"R8 configuration rules differ \(only_gradle=2 only_tandoor=1\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 seeds diff fails closed
        self._make_matching_pair(cand={"r8_dir_seeds": "org.example.release.MainActivity\n"})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"R8 seeds differ \(only_gradle=1 only_tandoor=0\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 Compose stack trace diff fails closed
        cand_no_compose = "org.example.release.MainActivity -> z.a:\norg.example.release.Repo -> a.b:\nComposeStackTrace -> $$compose:\n"
        self._make_matching_pair(cand={
            "proguard_map_bytes": cand_no_compose.encode("utf-8"),
            "r8_dir_mapping": cand_no_compose,
        })
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"Compose stack trace entries differ \(only_gradle=1 only_tandoor=0\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 original class drift fails closed and redacts private class names
        drifted_map = DEFAULT_MAPPING.replace("org.example.release.Repo", "org.private.SecretTandoorClass")
        self._make_matching_pair(cand={
            "proguard_map_bytes": drifted_map.encode("utf-8"),
            "r8_dir_mapping": drifted_map,
        })
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(
            str(ctx.exception),
            "R8 mapping classes differ (only_gradle=1 only_tandoor=1; synth=0/0 merged=0/0 unmerged=1/1)",
        )
        self.assertNotIn("SecretTandoorClass", str(ctx.exception))

    def test_r8_startup_optimization_dex_binding_and_class_breakdown(self):
        # Missing startupOptimization / startup DEX is reported directly via r8_metadata.
        ref_dex = {
            "base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity",)),
            "base/dex/classes2.dex": make_dex(classes=("a.b",)),
        }
        cand_dex = {"base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "z.b"))}
        startup_on = {"isDexLayoutOptimizationEnabled": True, "isProfileGuidedOptimizationEnabled": True}
        self._make_matching_pair(
            ref={
                "dex_files": ref_dex,
                "r8_json_bytes": default_r8_json(dex_files=ref_dex, startup_opt=startup_on),
            },
            cand={
                "dex_files": cand_dex,
                "r8_json_bytes": default_r8_json(dex_files=cand_dex, startup_opt=None),
            },
        )
        with self._mock_jdk(), self.assertRaisesRegex(
            hr.Blocked,
            r"R8 build metadata differs \(dex_layout_optimization, profile_guided_optimization, startup_dex\)",
        ):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 9.x plural isOptimizationsEnabled and resourceOptimization diffs fail closed.
        self._make_matching_pair(
            cand={"r8_json_bytes": default_r8_json(dex_files=cand_dex, isOptimizationsEnabled=False)},
        )
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"R8 build metadata differs \(optimization\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        self._make_matching_pair(
            cand={"r8_json_bytes": default_r8_json(dex_files=cand_dex, resource_opt={"isOptimizedShrinkingEnabled": False})},
        )
        with self._mock_jdk(), self.assertRaisesRegex(
            hr.Blocked,
            r"R8 build metadata differs \(optimized_resource_shrinking\)",
        ):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # r8.json dexFiles checksum mismatch against actual DEX payload fails closed.
        stale_dex = {"base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "stale.x"))}
        self._make_matching_pair(
            cand={"r8_json_bytes": default_r8_json(dex_files=stale_dex)},
        )
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "candidate r8.json dexFiles does not match AAB DEX"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Kept unobfuscated class drift fails closed before generic class-set diff and redacts names.
        ref_kept = DEFAULT_MAPPING + "org.private.SecretKept -> org.private.SecretKept:\n"
        self._make_matching_pair(
            ref={"proguard_map_bytes": ref_kept.encode("utf-8"), "r8_dir_mapping": ref_kept},
        )
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(str(ctx.exception), "R8 kept unobfuscated classes differ (only_gradle=1 only_tandoor=0)")
        self.assertNotIn("SecretKept", str(ctx.exception))

        # Actionable breakdown separates synth, horizontally merged/inlined, and unmerged classes.
        ref_map = (
            DEFAULT_MAPPING
            + "org.private.SynthA -> a.s1:\n"
            + '    # {"id":"com.android.tools.r8.synthesized"}\n'
            + "org.private.MergedIntoTandoor -> a.m1:\n"
            + "org.private.OnlyGradleReal -> a.r1:\n"
        )
        cand_map = (
            DEFAULT_MAPPING.replace(
                "org.example.release.Repo -> a.b:\n",
                "org.example.release.Repo -> z.b:\n"
                "    1:1:void org.private.MergedIntoTandoor.run():10:10 -> f\n",
            )
            + "org.private.Other$$ExternalSyntheticLambda0 -> z.s2:\n"
        )
        self._make_matching_pair(
            ref={"proguard_map_bytes": ref_map.encode("utf-8"), "r8_dir_mapping": ref_map},
            cand={"proguard_map_bytes": cand_map.encode("utf-8"), "r8_dir_mapping": cand_map},
        )
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(
            str(ctx.exception),
            "R8 mapping classes differ (only_gradle=3 only_tandoor=1; synth=1/1 merged=1/0 unmerged=1/0)",
        )
        for secret in ("SynthA", "MergedIntoTandoor", "OnlyGradleReal", "ExternalSyntheticLambda0"):
            self.assertNotIn(secret, str(ctx.exception))

    def test_service_loader_deobfuscation_and_dex_integrity(self):
        ref_map = (
            DEFAULT_MAPPING
            + "org.private.MyService -> a.i:\n"
            + "org.private.MyServiceImpl -> a.p:\n"
        )
        cand_map = (
            DEFAULT_MAPPING.replace(" -> a.b:", " -> z.b:")
            + "org.private.MyService -> q.i:\n"
            + "org.private.MyServiceImpl -> q.p:\n"
        )
        ref_dex = {"base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "a.b", "a.i", "a.p"))}
        cand_dex = {"base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "z.b", "q.i", "q.p"))}

        # Differently obfuscated META-INF/services entries match when deobfuscated via proguard.map.
        self._make_matching_pair(
            ref={
                "dex_files": ref_dex,
                "proguard_map_bytes": ref_map.encode("utf-8"),
                "r8_dir_mapping": ref_map,
                "root_entries": {
                    "base/root/META-INF/example.version": b"1.0.0\n",
                    "base/root/META-INF/services/a.i": b"a.p\n",
                },
            },
            cand={
                "dex_files": cand_dex,
                "proguard_map_bytes": cand_map.encode("utf-8"),
                "r8_dir_mapping": cand_map,
                "root_entries": {
                    "base/root/META-INF/example.version": b"1.0.0\n",
                    "base/root/META-INF/services/q.i": b"q.p\n",
                },
            },
        )
        with self._mock_jdk():
            result = hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                                reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertTrue(result["ok"])
        self.assertEqual(result["checks"]["services"], 1)

        # Missing service entry fails closed without leaking class names.
        self._make_matching_pair(
            ref={
                "dex_files": ref_dex,
                "proguard_map_bytes": ref_map.encode("utf-8"),
                "r8_dir_mapping": ref_map,
                "root_entries": {
                    "base/root/META-INF/example.version": b"1.0.0\n",
                    "base/root/META-INF/services/a.i": b"a.p\n",
                },
            },
            cand={
                "dex_files": cand_dex,
                "proguard_map_bytes": cand_map.encode("utf-8"),
                "r8_dir_mapping": cand_map,
            },
        )
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(str(ctx.exception), "AAB service loader inventory differs (only_gradle=1 only_tandoor=0)")
        self.assertNotIn("MyService", str(ctx.exception))

        # Provider implementation missing from DEX fails closed.
        cand_dex_missing_provider = {
            "base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "z.b", "q.i")),
        }
        self._make_matching_pair(
            ref={
                "dex_files": ref_dex,
                "proguard_map_bytes": ref_map.encode("utf-8"),
                "r8_dir_mapping": ref_map,
                "root_entries": {"base/root/META-INF/services/a.i": b"a.p\n"},
            },
            cand={
                "dex_files": cand_dex_missing_provider,
                "proguard_map_bytes": cand_map.encode("utf-8"),
                "r8_dir_mapping": cand_map,
                "root_entries": {"base/root/META-INF/services/q.i": b"q.p\n"},
            },
        )
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "service loader provider missing from candidate DEX"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Provider mismatch (different deobfuscated impl) fails closed.
        self._make_matching_pair(
            ref={
                "dex_files": ref_dex,
                "proguard_map_bytes": ref_map.encode("utf-8"),
                "r8_dir_mapping": ref_map,
                "root_entries": {"base/root/META-INF/services/a.i": b"a.p\n"},
            },
            cand={
                "dex_files": cand_dex,
                "proguard_map_bytes": cand_map.encode("utf-8"),
                "r8_dir_mapping": cand_map,
                "root_entries": {"base/root/META-INF/services/q.i": b"z.b\n"},
            },
        )
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"service loader entries differ \(count=1\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

    def test_resources_pb_normalized_parity_and_fail_closed_diffs(self):
        # Normalized resources.pb ignores source_pool, Source/comment, Reference compile flags,
        # and unordered Attribute.Symbol emission while checking all entries and values.
        ref_res = make_resources_pb(
            types_by_pkg={
                "org.example.release": [
                    (1, "string", [_pb_res_entry(0, "app_name", _pb_res_string_val("Safe"), include_source=True)]),
                    (2, "color", [_pb_res_entry(0, "primary", _pb_res_ref_val(0x7F020001, "color/base", include_compile_flags=True), include_source=True)]),
                    (3, "attr", [_pb_res_entry(0, "mode", _pb_res_attr_val([(0x7F030001, "id/a", 1), (0x7F030002, "id/b", 2)], include_source=True, include_compile_flags=True), include_source=True)]),
                ],
            },
            include_source_pool=True,
        )
        cand_res = make_resources_pb(
            types_by_pkg={
                "org.example.release": [
                    (1, "string", [_pb_res_entry(0, "app_name", _pb_res_string_val("Safe"), include_source=False)]),
                    (2, "color", [_pb_res_entry(0, "primary", _pb_res_ref_val(0x7F020001, "color/base", include_compile_flags=False), include_source=False)]),
                    (3, "attr", [_pb_res_entry(0, "mode", _pb_res_attr_val([(0x7F030002, "id/b", 2), (0x7F030001, "id/a", 1)], include_source=False, include_compile_flags=False), include_source=False)]),
                ],
            },
            include_source_pool=False,
        )
        self._make_matching_pair(ref={"resources_pb": ref_res}, cand={"resources_pb": cand_res})
        with self._mock_jdk():
            res = hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                             reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertTrue(res["ok"])

        # Real resource value change & extra custom resource type fail closed with redacted labels.
        cand_res_changed = make_resources_pb(
            types_by_pkg={
                "org.example.release": [
                    (1, "string", [_pb_res_entry(0, "secret_string_key", _pb_res_string_val("SecretChanged"))]),
                    (2, "color", [_pb_res_entry(0, "primary", _pb_res_ref_val(0x7F020001, "color/base"))]),
                    (3, "attr", [_pb_res_entry(0, "mode", _pb_res_attr_val([(0x7F030001, "id/a", 1), (0x7F030002, "id/b", 2)]))]),
                    (4, "privateCustomType", [_pb_res_entry(0, "x", _pb_res_string_val("v"))]),
                ],
            },
        )
        self._make_matching_pair(ref={"resources_pb": ref_res}, cand={"resources_pb": cand_res_changed})
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        msg = str(ctx.exception)
        self.assertIn("AAB resource table differs", msg)
        self.assertIn("string:only_gradle=1/only_tandoor=1", msg)
        self.assertIn("other:type_id/only_tandoor=1", msg)
        for secret in ("secret_string_key", "SecretChanged", "privateCustomType"):
            self.assertNotIn(secret, msg)

    def test_manifest_component_survival_profile_dependencies_and_compression(self):
        # Missing manifest service / application / activity-alias target in DEX fails closed.
        manifest_with_svc = make_manifest(
            application_name=".PrivateApp",
            extra_services=(".PrivateSyncService",),
            activity_aliases=((".LauncherAlias", ".MainActivity"),),
        )
        ref_dex_full = {
            "base/dex/classes.dex": make_dex(
                classes=(
                    "org.example.release.MainActivity",
                    "org.example.release.PrivateApp",
                    "org.example.release.PrivateSyncService",
                    "a.b",
                )
            )
        }
        cand_dex_missing_svc = {
            "base/dex/classes.dex": make_dex(
                classes=("org.example.release.MainActivity", "org.example.release.PrivateApp", "z.b")
            )
        }
        self._make_matching_pair(
            manifest=manifest_with_svc,
            ref={"dex_files": ref_dex_full},
            cand={"dex_files": cand_dex_missing_svc},
        )
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(str(ctx.exception), "missing manifest component classes in candidate DEX ({'service': 1})")
        self.assertNotIn("PrivateSyncService", str(ctx.exception))

        # Duplicate class across DEX files fails closed.
        self._make_matching_pair(
            cand={
                "dex_files": {
                    "base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "z.b")),
                    "base/dex/classes2.dex": make_dex(classes=("z.b",)),
                }
            }
        )
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "duplicate class definition across candidate DEX"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Baseline profile DEX CRC32 mismatch fails closed.
        wrong_prof = make_baseline_profile({"base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "other.c"))})
        self._make_matching_pair(cand={"profile_bytes": wrong_prof})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "baseline profile does not match DEX checksums"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # Baseline profile metadata DEX count mismatch fails closed.
        self._make_matching_pair(cand={"profile_meta_bytes": make_baseline_profile_meta(2)})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "corrupted baseline profile metadata"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # dependencies.pb: extra metadata-only (non-digest) entries in Gradle pass when digest-bearing libs match.
        self._make_matching_pair(
            ref={"dependencies_bytes": make_dependencies_pb(metadata_only=(("androidx.compose.ui", "ui", "1.12.0"),))},
            cand={"dependencies_bytes": make_dependencies_pb(metadata_only=())},
        )
        with self._mock_jdk():
            res = hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                             reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertTrue(res["ok"])
        self.assertEqual(res["checks"]["dependencies_with_digest"], 1)

        # dependencies.pb digest mismatch fails closed without leaking private coordinates.
        self._make_matching_pair(
            ref={"dependencies_bytes": make_dependencies_pb((("org.private.sdk", "secret-lib", "1.0", hashlib.sha256(b"a").digest()),))},
            cand={"dependencies_bytes": make_dependencies_pb((("org.private.sdk", "secret-lib", "1.0", hashlib.sha256(b"b").digest()),))},
        )
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(str(ctx.exception), "AAB dependencies.pb library digests differ (count=1)")
        self.assertNotIn("secret-lib", str(ctx.exception))

        # app-metadata.properties content mismatch fails closed.
        self._make_matching_pair(
            cand={"app_metadata_bytes": b"appMetadataVersion=1.1\nandroidGradlePluginVersion=9.4.0\n"},
        )
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "app-metadata.properties differs"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # ZIP compression method mismatch fails closed.
        self._make_matching_pair(cand={"stored_entries": ("base/assets/config/flags.json",)})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"ZIP compression differs.*'assets': 1"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

    def test_diagnose_reports_all_redacted_findings_without_weakening_qualify(self):
        ref_dex = {
            "base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity",)),
            "base/dex/classes2.dex": make_dex(classes=("a.b",)),
        }
        cand_dex = {"base/dex/classes.dex": make_dex(classes=("org.example.release.MainActivity", "z.b"))}
        startup_on = {"isDexLayoutOptimizationEnabled": True, "isProfileGuidedOptimizationEnabled": True}
        cand_map = DEFAULT_MAPPING.replace("org.example.release.Repo -> a.b:", "org.private.Extra -> z.b:")
        self._make_matching_pair(
            ref={
                "dex_files": ref_dex,
                "r8_json_bytes": default_r8_json(dex_files=ref_dex, startup_opt=startup_on),
                "dependencies_bytes": make_dependencies_pb(metadata_only=(("androidx.ui", "ui", "1.0"),)),
            },
            cand={
                "dex_files": cand_dex,
                "r8_json_bytes": default_r8_json(dex_files=cand_dex, startup_opt=None),
                "proguard_map_bytes": cand_map.encode("utf-8"),
                "r8_dir_mapping": cand_map,
                "dependencies_bytes": make_dependencies_pb(metadata_only=()),
            },
        )
        report = hr.diagnose_aabs(self.ref_aab, self.cand_aab)
        self.assertFalse(report["ok"])
        self.assertEqual(report["scope"], "static-aab-diagnostics-only")
        self.assertFalse(report["authorizes_qualification"])
        categories = [item["category"] for item in report["findings"]]
        self.assertEqual(categories, ["r8_metadata", "r8_classes"])
        self.assertIn("dex_layout_optimization, profile_guided_optimization, startup_dex", report["findings"][0]["message"])
        self.assertIn("only_gradle=1 only_tandoor=1; synth=0/0 merged=0/0 unmerged=1/1", report["findings"][1]["message"])
        self.assertNotIn("Extra", json.dumps(report))
        self.assertEqual(report["notes"], ["dependencies.pb metadata-only (non-digest) entries differ (gradle=1 tandoor=0)"])

        # CLI diagnose exits 1 when diffs exist and 0 when clean.
        diag_argv = ["diagnose", "--reference", str(self.ref_aab), "--candidate", str(self.cand_aab), "--json"]
        jbuf = io.StringIO()
        with redirect_stdout(jbuf), self.assertRaises(SystemExit) as exited:
            hr.main(diag_argv)
        self.assertEqual(exited.exception.code, 1)
        cli_payload = json.loads(jbuf.getvalue())
        self.assertFalse(cli_payload["ok"])
        self.assertFalse(cli_payload["authorizes_qualification"])

        self._make_matching_pair()
        hbuf = io.StringIO()
        with redirect_stdout(hbuf):
            hr.main(["diagnose", "--reference", str(self.ref_aab), "--candidate", str(self.cand_aab)])
        self.assertIn("no static AAB parity differences found", hbuf.getvalue())

    def test_diagnose_external_reports_require_both_sides_and_redact_all_drift(self):
        self._make_matching_pair(
            ref={"r8_dir_mapping": "org.private.StaleReference -> a:\n"},
            cand={"r8_dir_mapping": "org.private.StaleCandidate -> b:\n",
                  "r8_dir_config": "-keep class org.private.Rule { *; }\n",
                  "r8_dir_seeds": "org.private.Seed\n"},
        )
        args = ["diagnose", "--reference", str(self.ref_aab), "--candidate", str(self.cand_aab),
                "--reference-r8", str(self.ref_r8), "--json"]

        def blocked(argv):
            buf = io.StringIO()
            with redirect_stdout(buf), self.assertRaises(SystemExit) as exited:
                hr.main(argv)
            self.assertEqual(exited.exception.code, 1)
            self.assertNotIn("org.private", buf.getvalue())
            self.assertNotIn(str(self.root), buf.getvalue())
            result = json.loads(buf.getvalue())
            self.assertFalse(result["ok"])
            self.assertFalse(result["authorizes_qualification"])
            self.assertEqual(result["scope"], "static-aab-diagnostics-only")
            return result

        self.assertIn("both", blocked(args)["error"])
        args.extend(["--candidate-r8", str(self.cand_r8)])
        result = blocked(args)
        self.assertTrue(result["external_r8_checked"])
        self.assertEqual([f["category"] for f in result["findings"]],
                         ["r8_reports", "r8_reports", "r8_configuration", "r8_seeds"])
        (self.cand_r8 / "r8/seeds.txt").unlink()
        self.assertIn("presence differs", blocked(args)["findings"][-1]["message"])
        (self.cand_r8 / "mapping.txt").unlink()
        self.assertIn("missing R8 mapping", blocked(args)["error"])

    def test_gate_clones_cleanly_strips_secrets_and_wires_release_qualification(self):
        # Verify checkout excludes ignored credentials and uncommitted edits.
        source = self.root / "source"
        source.mkdir()
        git_env = {"PATH": os.environ["PATH"], "HOME": str(self.root), "GIT_CONFIG_NOSYSTEM": "1"}

        def git(*args):
            subprocess_run(["git", *args], cwd=source, env=git_env, check=True, capture_output=True)

        git("init")
        (source / ".gitignore").write_text("keystore.properties\nlocal.credentials.properties\ngoogle-services.json\n")
        (source / "androidApp").mkdir()
        (source / "androidApp/build.gradle.kts").write_text("tracked")
        git("add", ".")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "init")
        (source / "keystore.properties").write_text("storePassword=secret")
        (source / "androidApp/build.gradle.kts").write_text("dirty")
        dest = self.root / "cloned"
        hr.checkout(source, dest, git_env, None)
        self.assertFalse((dest / "keystore.properties").exists())
        self.assertEqual((dest / "androidApp/build.gradle.kts").read_text(), "tracked")

        # Reject debug variant before doing any work.
        with self.assertRaisesRegex(hr.Blocked, "non-debug variant"):
            hr.gate(source, self.root / "w-debug", expected_cert_sha256=SYNTHETIC_FP, variant="debug")

        # End-to-end gate command flow & secret environment redaction.
        commands = []
        envs = []

        def fake_subproc(args, cwd, **options):
            commands.append((args, cwd))
            envs.append(options.get("env", {}))
            if args[0] == "git":
                Path(args[-1]).mkdir()
            elif args[:2] == ["tandoor", "import"]:
                (cwd / "tandoor.xdl").write_text("project {}\n")
                (cwd / "tandoor.lock").write_text("[import]\nrelease\nstamp\n\n[import scope]\nandroid\n")
                (cwd / ".tandoor").mkdir(exist_ok=True)
                (cwd / ".tandoor/gradle.json").write_text("{}")
            elif args[0] == "./gradlew":
                out = cwd / "androidApp/build/outputs/bundle/release"
                out.mkdir(parents=True)
                (out / "app-release.aab").touch()
                (cwd / "androidApp/build/outputs/mapping/release").mkdir(parents=True)
            elif args[:2] == ["tandoor", "build"]:
                out = cwd / ".tandoor/release/androidApp"
                out.mkdir(parents=True)
                (out / "androidApp-release.aab").touch()
            return CompletedProcess(
                args,
                0,
                json.dumps({
                    "ok": True,
                    "variant": "release",
                    "gaps": [],
                    "order": [],
                    "signed": True,
                    "bundle": ".tandoor/release/androidApp/androidApp-release.aab",
                }),
            )

        with patch.object(homesafe.subprocess, "run", side_effect=fake_subproc), \
                patch.object(hr, "qualify", return_value={"ok": True, "unverified_limits": list(hr.UNVERIFIED_RUNTIME_LIMITS)}) as q, \
                patch.dict(os.environ, JAVA_HOME="/jdk", ANDROID_KEYSTORE_PASSWORD="top-secret",
                           TANDOOR_CMDLINE_TOOLS="24.0", TANDOOR_REMOTE_CACHE_URL="https://private.invalid"):
            work = self.root / "w-gate"
            work.mkdir()
            res = hr.gate(source, work, expected_cert_sha256=SYNTHETIC_FP)
        self.assertTrue(res["ok"])
        self.assertEqual([args[1] for args, _ in commands], ["clone", "import", "check", "--no-daemon", "build"])
        self.assertIn("--android-only", commands[1][0])
        self.assertIn("--offline", commands[2][0])
        self.assertIn("--no-build-cache", commands[3][0])
        self.assertEqual(commands[3][0][-1], ":androidApp:bundleRelease")
        self.assertIn("--bundle", commands[4][0])
        self.assertIn("--locked", commands[4][0])
        for env in envs:
            self.assertNotIn("ANDROID_KEYSTORE_PASSWORD", env)
            self.assertNotIn("TANDOOR_REMOTE_CACHE_URL", env)
            self.assertEqual(env.get("TANDOOR_CMDLINE_TOOLS"), "24.0")
        self.assertEqual(q.call_count, 1)
        self.assertEqual(q.call_args.kwargs["expected_cert_sha256"], SYNTHETIC_FP)
        self.assertTrue(str(q.call_args.kwargs["reference_r8"]).endswith("androidApp/build/outputs/mapping/release"))
        self.assertTrue(str(q.call_args.kwargs["candidate_r8"]).endswith(".tandoor/release/androidApp"))

    def test_diagnose_source_checks_unsigned_aabs_and_r8_reports_without_authorizing(self):
        source = self.root / "src-diag"
        source.mkdir()
        self._make_matching_pair(
            ref={"include_sig": False},
            cand={"include_sig": False},
        )
        # diagnose_aabs with allow_unsigned=True tolerates symmetric unsigned AABs (noting it)
        # while catching one-sided signing or R8 configuration/seeds differences.
        ok_diag = hr.diagnose_aabs(
            self.ref_aab, self.cand_aab,
            reference_r8=self.ref_r8, candidate_r8=self.cand_r8,
            allow_unsigned=True,
        )
        self.assertTrue(ok_diag["ok"])
        self.assertFalse(ok_diag["authorizes_qualification"])
        self.assertEqual(ok_diag["scope"], "static-aab-diagnostics-only")
        self.assertTrue(any("unsigned" in n for n in ok_diag["notes"]))
        self.assertTrue(ok_diag["external_r8_checked"])
        self.assertFalse(hr.diagnose_aabs(self.ref_aab, self.cand_aab)["ok"])
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, "missing META-INF/MANIFEST.MF"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 configuration mismatch is reported in diagnose_aabs when R8 dirs are supplied.
        (self.cand_r8 / "r8/configuration.txt").write_text("-keep class org.private.OnlyInTandoor { *; }\n", encoding="utf-8")
        bad_cfg = hr.diagnose_aabs(
            self.ref_aab, self.cand_aab,
            reference_r8=self.ref_r8, candidate_r8=self.cand_r8,
            allow_unsigned=True,
        )
        self.assertFalse(bad_cfg["ok"])
        self.assertTrue(any(f["category"] == "r8_configuration" for f in bad_cfg["findings"]))
        self.assertNotIn("OnlyInTandoor", json.dumps(bad_cfg))

        # One-sided unsigned AAB fails closed even with allow_unsigned=True.
        self._make_matching_pair(ref={"include_sig": True}, cand={"include_sig": False})
        one_sided = hr.diagnose_aabs(self.ref_aab, self.cand_aab, allow_unsigned=True)
        self.assertFalse(one_sided["ok"])
        self.assertTrue(any(f["category"] == "signing_structure" for f in one_sided["findings"]))

        # diagnose-source wires end-to-end build + diagnose_aabs(allow_unsigned=True) and rejects debug variants.
        with self.assertRaisesRegex(hr.Blocked, "non-debug variant"):
            hr.diagnose_source(source, self.root / "w-diag-debug", variant="debug")

        def fake_subproc(args, cwd, **options):
            if args[0] == "git":
                Path(args[-1]).mkdir()
            elif args[:2] == ["tandoor", "import"]:
                (cwd / "tandoor.xdl").write_text("project {}\n")
                (cwd / "tandoor.lock").write_text("[import]\nrelease\nstamp\n\n[import scope]\nandroid\n")
                (cwd / ".tandoor").mkdir(exist_ok=True)
                (cwd / ".tandoor/gradle.json").write_text("{}")
            elif args[0] == "./gradlew":
                out = cwd / "androidApp/build/outputs/bundle/release"
                out.mkdir(parents=True)
                (out / "app-release-unsigned.aab").touch()
                (cwd / "androidApp/build/outputs/mapping/release").mkdir(parents=True)
            elif args[:2] == ["tandoor", "build"]:
                out = cwd / ".tandoor/release/androidApp"
                out.mkdir(parents=True)
                (out / "androidApp-release-unsigned.aab").touch()
            return CompletedProcess(
                args,
                0,
                json.dumps({
                    "ok": True,
                    "variant": "release",
                    "gaps": [],
                    "order": [],
                    "signed": False,
                    "bundle": ".tandoor/release/androidApp/androidApp-release-unsigned.aab",
                }),
            )

        # The signed gate rejects the very build report used by source diagnostics.
        with patch.object(homesafe.subprocess, "run", side_effect=fake_subproc), patch.object(hr, "qualify") as qualify:
            with self.assertRaisesRegex(hr.Blocked, "invalid Tandoor AAB output"):
                hr.gate(source, self.root / "w-unsigned", expected_cert_sha256=SYNTHETIC_FP)
            qualify.assert_not_called()

        fake_diag = {"ok": True, "scope": "static-aab-diagnostics-only", "authorizes_qualification": False,
                     "findings": [], "notes": [], "summary": {}, "unverified_limits": list(hr.UNVERIFIED_RUNTIME_LIMITS)}
        with patch.object(homesafe.subprocess, "run", side_effect=fake_subproc), \
                patch.object(hr, "diagnose_aabs", return_value=fake_diag) as diag_mock:
            buf = io.StringIO()
            with redirect_stdout(buf):
                hr.main(["diagnose-source", str(source), "--json"])
            payload = json.loads(buf.getvalue())
            self.assertTrue(payload["ok"])
            self.assertFalse(payload["authorizes_qualification"])
            self.assertTrue(diag_mock.call_args.kwargs["allow_unsigned"])
            self.assertTrue(str(diag_mock.call_args.kwargs["reference_r8"]).endswith("androidApp/build/outputs/mapping/release"))
            self.assertTrue(str(diag_mock.call_args.kwargs["candidate_r8"]).endswith(".tandoor/release/androidApp"))

    def test_cli_outputs_human_and_json_with_unverified_limits(self):
        self._make_matching_pair(abis=("arm64-v8a", "x86_64"))
        argv = [
            "compare",
            "--reference", str(self.ref_aab),
            "--candidate", str(self.cand_aab),
            "--reference-r8", str(self.ref_r8),
            "--candidate-r8", str(self.cand_r8),
            "--expected-cert-sha256", SYNTHETIC_FP,
        ]
        with patch.dict(os.environ, self.env, clear=True), self._mock_jdk():
            buf = io.StringIO()
            with redirect_stdout(buf):
                hr.main(argv)
            human = buf.getvalue()
            self.assertIn("Strict release AAB static qualification passed", human)
            self.assertIn("Unverified runtime limits:", human)
            self.assertIn("Play Store APK splitting", human)

            jbuf = io.StringIO()
            with redirect_stdout(jbuf):
                hr.main([*argv, "--json"])
            payload = json.loads(jbuf.getvalue())
            self.assertTrue(payload["ok"])
            self.assertEqual(payload["unverified_limits"], list(hr.UNVERIFIED_RUNTIME_LIMITS))

            self.assertNotIn("bundletool", payload["checks"])
            jar = self.root / "bundletool.jar"
            split_args = [*argv, "--bundletool", str(jar), "--json"]
            counts = {"devices": 2, "apks": 6}
            with patch("homesafe_splits.compare_splits", return_value=counts) as probe:
                buf = io.StringIO()
                with redirect_stdout(buf):
                    hr.main(split_args)
                probe.assert_called_once_with(
                    self.ref_aab, self.cand_aab, bundletool=jar, expected_package="org.example.release",
                    expected_version_code=42, expected_abis={"arm64-v8a", "x86_64"}, env=self.env,
                )
                payload = json.loads(buf.getvalue())
                self.assertEqual(payload["checks"]["bundletool"], counts)
                self.assertIn("matched_apk_pairs=6", hr._format_human_summary(payload))
                self.assertIn("Play Store", hr._format_human_summary(payload))

                probe.side_effect = hr.Blocked("split verification failed")
                buf = io.StringIO()
                with redirect_stdout(buf), self.assertRaises(SystemExit) as exited:
                    hr.main(split_args)
                self.assertEqual(exited.exception.code, 1)
                payload = json.loads(buf.getvalue())
                self.assertFalse(payload["ok"])
                self.assertFalse(payload["authorizes_qualification"])
                self.assertEqual(payload["error"], "split verification failed")

        # Failure in --json mode exits 1 with redacted error and unverified_limits.
        with patch.dict(os.environ, self.env, clear=True), self._mock_jdk(keytool_cand=keytool_output(OTHER_FP)):
            jbuf = io.StringIO()
            with redirect_stdout(jbuf), self.assertRaises(SystemExit) as exited:
                hr.main([*argv, "--json"])
            self.assertEqual(exited.exception.code, 1)
            payload = json.loads(jbuf.getvalue())
            self.assertFalse(payload["ok"])
            self.assertIn("fingerprint does not match expected", payload["error"])
            self.assertNotIn(OTHER_FP, payload["error"])
            self.assertEqual(payload["unverified_limits"], list(hr.UNVERIFIED_RUNTIME_LIMITS))


if __name__ == "__main__":
    unittest.main()
