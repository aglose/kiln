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
from zipfile import ZipFile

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
    line_offset=0,
):
    app_attrs = [_pb_attr(ANDROID_NS, "label", "Example", line=10 + line_offset)]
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


def make_resources_pb(packages=(("org.example.release", 0x7F),)):
    out = bytearray()
    for pkg_name, pkg_id in packages:
        pkg = _pb_bytes(1, _pb_varint(1, pkg_id)) + _pb_bytes(2, pkg_name)
        out += _pb_bytes(2, pkg)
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


def make_dex(version=b"039", class_defs_size=5, extra_bytes=b""):
    size = 0x70 + len(extra_bytes)
    buf = bytearray(size)
    buf[0:8] = b"dex\n" + version + b"\0"
    struct.pack_into("<II", buf, 32, size, 0x70)
    struct.pack_into("<I", buf, 96, class_defs_size)
    buf[0x70:] = extra_bytes
    return bytes(buf)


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


def default_r8_json(**overrides):
    data = {
        "version": "8.9.35",
        "options": {
            "minApiLevel": 26,
            "isDebugModeEnabled": False,
            "isShrinkingEnabled": True,
            "isObfuscationEnabled": True,
            "isOptimizationEnabled": True,
            "isAccessModificationEnabled": True,
            "isProGuardCompatibilityModeEnabled": False,
        },
    }
    if "version" in overrides:
        data["version"] = overrides.pop("version")
    data["options"].update(overrides)
    return json.dumps(data).encode("utf-8")


DEFAULT_MAPPING = (
    "# compiler: R8\n"
    "org.example.release.MainActivity -> a.a:\n"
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
    profile_bytes=b"pro\x00010\x00data",
    profile_meta_bytes=b"prm\x00002\x00meta",
    include_app_metadata=True,
    debug_symbols=None,
    sig_alias="UPLOAD",
    include_sig=True,
    extra_entries=None,
    omit_from_manifest=(),
    weak_manifest_entries=(),
    duplicate_entry=None,
):
    entries = {
        "BundleConfig.pb": make_bundle_config() if bundle_config is None else bundle_config,
        "base/manifest/AndroidManifest.xml": make_manifest() if manifest is None else manifest,
        "base/resources.pb": make_resources_pb() if resources_pb is None else resources_pb,
    }
    for dex_name, dex_data in (dex_files or {"base/dex/classes.dex": make_dex()}).items():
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
        entries[hr.R8_METADATA_ENTRY] = default_r8_json() if r8_json_bytes is None else r8_json_bytes
    if include_d8_json:
        entries[hr.D8_METADATA_ENTRY] = b'{"version":"8.9.35"}'
    if include_proguard_map:
        entries[hr.PROGUARD_MAP_ENTRY] = (
            DEFAULT_MAPPING.encode("utf-8") if proguard_map_bytes is None else proguard_map_bytes
        )
    if include_profile:
        entries[hr.PROFILE_ENTRY] = profile_bytes
        entries[hr.PROFILE_META_ENTRY] = profile_meta_bytes
    if include_app_metadata:
        entries[hr.APP_METADATA_ENTRY] = b"appMetadataVersion=1.1\nandroidGradlePluginVersion=9.3.2\n"
    if debug_symbols:
        for rel, data in debug_symbols.items():
            entries[hr.DEBUG_SYMBOLS_PREFIX + rel] = data
    if extra_entries:
        entries.update(extra_entries)

    with ZipFile(path, "w") as archive:
        if include_sig:
            archive.writestr("META-INF/MANIFEST.MF", make_manifest_mf(entries, omit=omit_from_manifest, weak_only=weak_manifest_entries))
            archive.writestr(f"META-INF/{sig_alias}.SF", b"Signature-Version: 1.0\r\n")
            archive.writestr(f"META-INF/{sig_alias}.RSA", b"PKCS7-SYNTHETIC")
        for name, data in sorted(entries.items()):
            archive.writestr(name, data)
        if duplicate_entry is not None:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                archive.writestr(duplicate_entry, b"dup")


def write_r8_dir(directory, *, mapping=DEFAULT_MAPPING, config=DEFAULT_CONFIG, seeds=DEFAULT_SEEDS, kiln_layout=False):
    directory.mkdir(parents=True, exist_ok=True)
    if mapping is not None:
        (directory / "mapping.txt").write_bytes(mapping.encode("utf-8") if isinstance(mapping, str) else mapping)
    sub = directory / "r8" if kiln_layout else directory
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
        self.cand_aab = self.root / "kiln-release.aab"
        self.ref_r8 = self.root / "gradle-r8"
        self.cand_r8 = self.root / "kiln-r8"
        self.env = {"JAVA_HOME": "/fake-jdk", "PATH": os.environ.get("PATH", "")}

    def _make_matching_pair(self, **overrides):
        ref_opts = dict(overrides.pop("ref", {}))
        cand_opts = dict(overrides.pop("cand", {}))
        ref_map = ref_opts.pop("r8_dir_mapping", DEFAULT_MAPPING)
        cand_map = cand_opts.pop("r8_dir_mapping", DEFAULT_MAPPING.replace(" -> a.a:", " -> z.a:"))
        ref_cfg = ref_opts.pop("r8_dir_config", DEFAULT_CONFIG)
        cand_cfg = cand_opts.pop(
            "r8_dir_config",
            "# checkout /tmp/b\n-keep class org.example.release.MainActivity { public void onCreate(android.os.Bundle); }\n-dontwarn javax.annotation.**\n",
        )
        ref_seeds = ref_opts.pop("r8_dir_seeds", DEFAULT_SEEDS)
        cand_seeds = cand_opts.pop("r8_dir_seeds", DEFAULT_SEEDS)

        ref_aab_opts = {
            "dex_files": {
                "base/dex/classes.dex": make_dex(class_defs_size=3),
                "base/dex/classes2.dex": make_dex(class_defs_size=2),
            },
            "manifest": make_manifest(line_offset=1),
            "res_entries": {"base/res/layout/main.xml": _pb_xml_element("LinearLayout", line=2)},
            "bundle_config": make_bundle_config(bundletool_ver="1.18.2"),
            "proguard_map_bytes": DEFAULT_MAPPING.encode("utf-8"),
            **overrides,
            **ref_opts,
        }
        cand_aab_opts = {
            "dex_files": {"base/dex/classes.dex": make_dex(class_defs_size=5)},
            "manifest": make_manifest(line_offset=99),
            "res_entries": {"base/res/layout/main.xml": _pb_xml_element("LinearLayout", line=40)},
            "bundle_config": make_bundle_config(bundletool_ver="1.18.3"),
            "proguard_map_bytes": DEFAULT_MAPPING.replace(" -> a.a:", " -> z.a:").encode("utf-8"),
            **overrides,
            **cand_opts,
        }
        build_aab(self.ref_aab, **ref_aab_opts)
        build_aab(self.cand_aab, **cand_aab_opts)
        write_r8_dir(self.ref_r8, mapping=ref_map, config=ref_cfg, seeds=ref_seeds, kiln_layout=False)
        write_r8_dir(self.cand_r8, mapping=cand_map, config=cand_cfg, seeds=cand_seeds, kiln_layout=True)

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
        self.assertEqual(checks["kiln_dex_files"], 1)
        self.assertEqual(checks["r8_rules"], 2)
        self.assertEqual(checks["r8_mapped_classes"], 3)
        self.assertEqual(checks["r8_compose_entries"], 1)
        self.assertEqual(checks["r8_seeds"], 2)
        self.assertEqual(checks["debug_symbols"], 1)
        self.assertEqual(result["unverified_limits"], list(hr.UNVERIFIED_RUNTIME_LIMITS))
        self.assertTrue(any("runtime" in item.lower() for item in result["unverified_limits"]))
        self.assertTrue(any("play" in item.lower() for item in result["unverified_limits"]))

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
            ref={"manifest": make_manifest(package="org.private.alpha", version_code="42", version_name="2.0")},
            cand={"manifest": make_manifest(package="org.private.beta", version_code="43", version_name="2.1")},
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
        # ABI mismatch between Gradle and Kiln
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
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"R8 configuration rules differ \(only_gradle=2 only_kiln=1\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 seeds diff fails closed
        self._make_matching_pair(cand={"r8_dir_seeds": "org.example.release.MainActivity\n"})
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"R8 seeds differ \(only_gradle=1 only_kiln=0\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 Compose stack trace diff fails closed
        cand_no_compose = "org.example.release.MainActivity -> z.a:\norg.example.release.Repo -> a.b:\nComposeStackTrace -> $$compose:\n"
        self._make_matching_pair(cand={
            "proguard_map_bytes": cand_no_compose.encode("utf-8"),
            "r8_dir_mapping": cand_no_compose,
        })
        with self._mock_jdk(), self.assertRaisesRegex(hr.Blocked, r"Compose stack trace entries differ \(only_gradle=1 only_kiln=0\)"):
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)

        # R8 original class drift fails closed and redacts private class names
        drifted_map = DEFAULT_MAPPING.replace("org.example.release.Repo", "org.private.SecretKilnClass")
        self._make_matching_pair(cand={
            "proguard_map_bytes": drifted_map.encode("utf-8"),
            "r8_dir_mapping": drifted_map,
        })
        with self._mock_jdk(), self.assertRaises(hr.Blocked) as ctx:
            hr.qualify(self.ref_aab, self.cand_aab, expected_cert_sha256=SYNTHETIC_FP,
                       reference_r8=self.ref_r8, candidate_r8=self.cand_r8, env=self.env)
        self.assertEqual(str(ctx.exception), "R8 mapping classes differ (only_gradle=1 only_kiln=1)")
        self.assertNotIn("SecretKilnClass", str(ctx.exception))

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
            elif args[:2] == ["kiln", "import"]:
                (cwd / "kiln.xdl").write_text("project {}\n")
                (cwd / "kiln.lock").write_text("[import]\nrelease\nstamp\n\n[import scope]\nandroid\n")
                (cwd / ".kiln").mkdir(exist_ok=True)
                (cwd / ".kiln/gradle.json").write_text("{}")
            elif args[0] == "./gradlew":
                out = cwd / "androidApp/build/outputs/bundle/release"
                out.mkdir(parents=True)
                (out / "app-release.aab").touch()
                (cwd / "androidApp/build/outputs/mapping/release").mkdir(parents=True)
            elif args[:2] == ["kiln", "build"]:
                out = cwd / ".kiln/release/androidApp"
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
                    "bundle": ".kiln/release/androidApp/androidApp-release.aab",
                }),
            )

        with patch.object(homesafe.subprocess, "run", side_effect=fake_subproc), \
                patch.object(hr, "qualify", return_value={"ok": True, "unverified_limits": list(hr.UNVERIFIED_RUNTIME_LIMITS)}) as q, \
                patch.dict(os.environ, JAVA_HOME="/jdk", ANDROID_KEYSTORE_PASSWORD="top-secret",
                           KILN_REMOTE_CACHE_URL="https://private.invalid"):
            work = self.root / "w-gate"
            work.mkdir()
            res = hr.gate(source, work, expected_cert_sha256=SYNTHETIC_FP)
        self.assertTrue(res["ok"])
        self.assertEqual([args[1] for args, _ in commands], ["clone", "import", "check", "--no-daemon", "build"])
        self.assertIn("--android-only", commands[1][0])
        self.assertIn("--offline", commands[2][0])
        self.assertEqual(commands[3][0][-1], ":androidApp:bundleRelease")
        self.assertIn("--bundle", commands[4][0])
        self.assertIn("--locked", commands[4][0])
        for env in envs:
            self.assertNotIn("ANDROID_KEYSTORE_PASSWORD", env)
            self.assertNotIn("KILN_REMOTE_CACHE_URL", env)
        self.assertEqual(q.call_count, 1)
        self.assertEqual(q.call_args.kwargs["expected_cert_sha256"], SYNTHETIC_FP)
        self.assertTrue(str(q.call_args.kwargs["reference_r8"]).endswith("androidApp/build/outputs/mapping/release"))
        self.assertTrue(str(q.call_args.kwargs["candidate_r8"]).endswith(".kiln/release/androidApp"))

    def test_cli_outputs_human_and_json_with_unverified_limits(self):
        self._make_matching_pair()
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
