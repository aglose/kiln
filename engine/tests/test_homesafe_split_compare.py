"""Synthetic bundletool archives and simulated SDK output. No JVM or Android SDK."""
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import warnings
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

from homesafe import Blocked
from homesafe_split_compare import _launcher, compare_archives
from test_homesafe_release import _pb_bytes as pb, _pb_varint

PACKAGE = "private.example"
ABI = "arm64-v8a"
LIB = "lib/arm64-v8a/libprivate.so"
CERT = b"Signer #1 certificate SHA-256 digest: " + b"a" * 64 + b"\n"
BASE = b"package: name='private.example' versionCode='7' versionName='3'\n"
LAUNCHER = b"launchable-activity: name='private.example.Main'\n"


HEADER = b"""N: android=http://schemas.android.com/apk/res/android (line=1)
  E: manifest (line=1)
    A: package="private.example" (Raw: "private.example")
    E: application (line=3)
"""
FILTER = b"""        E: intent-filter (line=7)
          E: action (line=8)
            A: android:name(0x01010003)="android.intent.action.MAIN"
          E: category (line=9)
            A: android:name(0x01010003)="android.intent.category.LAUNCHER"
"""
ACTIVITY = b"""      E: activity (line=4)
        A: http://schemas.android.com/apk/res/android:name(0x01010003)=".Main"
"""
EXPORTED = b"        A: android:exported(0x01010010)=true\n"
ALIAS = b"""      E: activity-alias (line=6)
        A: android:name(0x01010003)="Icon"
        A: android:targetActivity(0x01010202)=".Main"
""" + EXPORTED + FILTER
DIRECT = HEADER + ACTIVITY + EXPORTED + FILTER


def zipped(entries):
    data = io.BytesIO()
    with ZipFile(data, "w") as archive, warnings.catch_warnings():
        warnings.filterwarnings("ignore", "Duplicate name", UserWarning)
        for path, value in entries:
            archive.writestr(path, value)
    return data.getvalue()


def device(configs=("en", "arm64_v8a"), *, master=True, lib=LIB, payload=b"elf",
           missing=None, extra=(), inner=(), toc=None, split_entries=None):
    apk_set = pb(1, pb(1, "base"))
    files = []
    for suffix in (("master",) if master else ()) + configs:
        path = f"splits/base-{suffix}.apk"
        metadata = _pb_varint(2, 1) if suffix == "master" else pb(1, "config." + suffix)
        apk_set += pb(2, pb(2, path) + pb(3, metadata))
        if suffix != missing:
            entries = [("AndroidManifest.xml", suffix.encode()), *inner, *(split_entries or {}).get(suffix, ())]
            if suffix == "arm64_v8a":
                entries.append((lib, payload))
            files.append((path, zipped(entries)))
    if toc is None:
        toc = pb(4, PACKAGE) + pb(1, pb(2, apk_set))
    return zipped([("toc.pb", toc), *files, *extra])


class SplitComparison(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.env = dict(TMPDIR=temp.name, HOME=temp.name, JAVA_HOME="/jdk", ANDROID_HOME="/sdk")
        self.responses = {}
        runner = patch.object(subprocess, "run", side_effect=self.fake_run)
        self.sdk = runner.start()
        self.addCleanup(runner.stop)

    def fake_run(self, args, *, cwd, env, timeout, stdin, stdout, stderr):
        self.assertEqual((stdin, stdout, stderr), (subprocess.DEVNULL, subprocess.PIPE, subprocess.DEVNULL))
        self.assertEqual(env, self.env)
        self.assertGreater(timeout, 0)
        if "xmltree" in args:
            self.assertEqual(args[-2:], ["--file", "AndroidManifest.xml"])
            return self.responses.get(self.sdk.call_count, subprocess.CompletedProcess(args, 0, DIRECT))
        with ZipFile(args[-1]) as apk:
            suffix = apk.read("AndroidManifest.xml")
        if "verify" in args:
            self.assertIn(Path("/sdk/build-tools/36.0.0/lib/apksigner.jar"), args)
            self.assertIn("--print-certs", args)
            output = CERT
        else:
            self.assertEqual(args[:3], [Path("/sdk/build-tools/36.0.0/aapt2"), "dump", "badging"])
            output = BASE + LAUNCHER if suffix == b"master" else BASE.rstrip() + b" split='config." + suffix + b"'\n"
        return self.responses.get(self.sdk.call_count, subprocess.CompletedProcess(args, 0, output))

    def compare(self, ref, cand, abi=ABI):
        self.sdk.reset_mock()
        return compare_archives(io.BytesIO(ref), io.BytesIO(cand), abi=abi,
                                expected_package=PACKAGE, expected_version_code=7, env=self.env)

    def test_verified_pairs_ignore_order_and_allow_explicit_no_native(self):
        self.assertEqual(self.compare(device(), device(("arm64_v8a", "en"))), 3)
        self.assertEqual(self.sdk.call_count, 14)
        small = device(("en",))
        self.assertEqual(self.compare(small, small, None), 2)
        self.assertEqual(self.sdk.call_count, 10)
        self.assertFalse(list(Path(self.env["TMPDIR"]).iterdir()))

    def test_reject_incomplete_duplicate_malformed_or_unsafe_even_on_both_sides(self):
        for index, data in enumerate((
            b"private", device(toc=b"\x80"), device(master=False), device(()),
            device(missing="en"), device(("en", "en")), device(extra=[("toc.pb", b"x")]),
            device(extra=[("../private.apk", b"x")]), device(extra=[("splits/extra.apk", b"x")]),
            device(inner=[("AndroidManifest.xml", b"x")]), device(inner=[("../private", b"x")]),
            device(inner=[("private\\file", b"x")]), device(lib="lib/x86/libprivate.so"),
            device(payload=b""), device(("en",)), device(("arm64_v8a", "x86_64")),
        )):
            with self.subTest(index=index), self.assertRaises(Blocked) as error:
                self.compare(data, data)
            self.assertNotIn("private", str(error.exception))

    def test_selected_abi_and_exact_native_payload(self):
        for candidate in (device(("de", "arm64_v8a")), device(("arm64_v8a",)),
                          device(payload=b"changed"), device(lib="lib/arm64-v8a/other.so")):
            with self.assertRaises(Blocked):
                self.compare(device(), candidate)
        with self.assertRaises(Blocked):
            self.compare(device(), device(), None)
        for invalid in (device(()), device(("en",), inner=[(LIB, b"elf")])):
            with self.assertRaises(Blocked):
                self.compare(invalid, invalid, None)

    def assert_asset_mismatch(self, reference, candidate):
        with self.assertRaises(Blocked) as error:
            self.compare(device(split_entries=reference), device(split_entries=candidate))
        # Neither a private asset path nor the bytes or their hashes may escape.
        self.assertEqual(str(error.exception), "split assets differ")
        self.assertFalse(list(Path(self.env["TMPDIR"]).iterdir()))

    def test_assets_match_per_split_by_path_bytes_and_compression(self):
        name = "assets/composeResources/private.package/values/strings.commonMain.cvr"
        data = b"private finding"
        reference = {"master": [(name, data)]}
        compressed = ZipInfo(name)
        compressed.compress_type = ZIP_DEFLATED
        for candidate in ({}, {"master": [(name, b"private changed")]},
                          {"master": [(name + ".old", data)]},
                          {"master": [(name, data), ("assets/private.txt", b"private")]},
                          {"master": [(compressed, data)]}, {"en": [(name, data)]},
                          {"master": [(name, data)], "arm64_v8a": [(name, data)]}):
            self.assert_asset_mismatch(reference, candidate)
        # Compare the tail too, even with the same length and a shared first chunk.
        prefix = b"x" * (1024 * 1024)
        self.assert_asset_mismatch({"en": [(compressed, prefix + b"a")]},
                                   {"en": [(compressed, prefix + b"b")]})
        entries = [(compressed, data), ("assets/private.txt", b"private")]
        self.assertEqual(self.compare(device(split_entries={"master": entries}),
                                      device(split_entries={"master": entries[::-1]})), 3)

    def test_only_exact_dexopt_profile_contents_are_allowed_to_differ(self):
        for path in ("assets/dexopt/baseline.prof", "assets/dexopt/baseline.profm"):
            reference = {"master": [(path, b"reference")]}
            candidate = {"master": [(path, b"different DEX identifiers")]}
            self.assertEqual(self.compare(device(split_entries=reference), device(split_entries=candidate)), 3)
            compressed = ZipInfo(path)
            compressed.compress_type = ZIP_DEFLATED
            self.assert_asset_mismatch(reference, {})
            self.assert_asset_mismatch({}, candidate)
            self.assert_asset_mismatch(reference, {"en": candidate["master"]})
            self.assert_asset_mismatch(reference, {"master": [(compressed, b"reference")]})
            for other in (path + ".bak", path.replace("dexopt", "private"), path.replace("baseline", "other")):
                self.assert_asset_mismatch({"master": [(other, b"private")]}, {"master": [(other, b"changed")]})

    def test_alias_without_badging_and_disabled_alternative(self):
        disabled = ALIAS.replace(b"Icon", b"Other").replace(
            EXPORTED, b"        A: android:enabled(0x0101000e)=(type 0x12)0x0\n" + EXPORTED)
        alternatives = b"".join(disabled.replace(b"Other", f"Other{i}".encode()) for i in range(15))
        shortcut = ALIAS.replace(b"Icon", b"Shortcut").replace(b"LAUNCHER", b"DEFAULT")
        enabled = ALIAS.replace(EXPORTED, b"        A: android:enabled=true\n" + EXPORTED)
        tree = HEADER + ACTIVITY + alternatives + shortcut + enabled
        self.assertEqual(_launcher(tree, PACKAGE), (PACKAGE + ".Icon", PACKAGE + ".Main"))
        self.responses = {i: subprocess.CompletedProcess([], 0, value)
                          for i, value in ((2, BASE), (3, tree), (9, BASE), (10, tree))}
        self.assertEqual(self.compare(device(), device()), 3)
        for changed in (tree.replace(b"Icon", b"NewIcon"), tree.replace(b".Main", b".OtherTarget")):
            self.responses[10] = subprocess.CompletedProcess([], 0, changed)
            with self.assertRaisesRegex(Blocked, "launchers"):
                self.compare(device(), device())

    def test_invalid_launcher_and_alias_targets_fail_closed(self):
        for tree in (
            b"", HEADER, HEADER + ALIAS, HEADER + ACTIVITY + ALIAS.replace(b".Main", b".Missing"),
            HEADER + ACTIVITY + b"        A: android:enabled=false\n" + ALIAS,
            HEADER + ACTIVITY + ALIAS.replace(b"true", b"false"),
            HEADER + ACTIVITY + ALIAS.replace(b"true", b"unknown"),
            HEADER + ACTIVITY + ALIAS.replace(b'="Icon"', b'=""'),
            HEADER + ACTIVITY + ALIAS + ALIAS.replace(b"Icon", b"Second"),
            HEADER + ACTIVITY + ALIAS + ALIAS,
            DIRECT.replace(b"true", b"false"), DIRECT.replace(b"LAUNCHER", b"DEFAULT"),
            DIRECT.replace(b"  E: category", b"E: intent-filter\n          E: category"),
            DIRECT.replace(b"private.example", b"wrong.package"), DIRECT + b"malformed",
        ):
            with self.subTest(tree=tree), self.assertRaises(Blocked):
                _launcher(tree, PACKAGE)

    def test_sdk_failures_signer_and_manifest_drift_are_redacted(self):
        for index, output in (
            (1, b""), (1, CERT.replace(b"#1", b"#2")), (1, CERT + CERT), (4, CERT.replace(b"a" * 64, b"b" * 64)),
            (8, CERT.replace(b"a" * 64, b"c" * 64)), (9, BASE + BASE + LAUNCHER),
            (9, BASE + LAUNCHER.replace(b"Main", b"Other")),
            (9, BASE.replace(b"7", b"8") + LAUNCHER),
            (9, BASE.replace(b"example", b"other") + LAUNCHER),
            (12, BASE), (12, BASE.rstrip() + b" split='config.de'"),
        ):
            self.responses = {index: subprocess.CompletedProcess([], 0, output)}
            with self.subTest(index=index, output=output), self.assertRaises(Blocked) as error:
                self.compare(device(), device())
            self.assertNotIn("private", str(error.exception))
        self.responses = {1: subprocess.CompletedProcess([], 1, b"private")}
        with self.assertRaisesRegex(Blocked, "signature verification failed"):
            self.compare(device(), device())
        self.sdk.side_effect = subprocess.TimeoutExpired("private", 120)
        with self.assertRaisesRegex(Blocked, "signature verification timed out"):
            self.compare(device(), device())


if __name__ == "__main__":
    unittest.main()
