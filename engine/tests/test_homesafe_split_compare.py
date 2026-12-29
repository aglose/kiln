"""Synthetic bundletool archives and simulated SDK output. No JVM or Android SDK."""
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import warnings
from zipfile import ZipFile

from homesafe import Blocked
from homesafe_split_compare import compare_archives
from test_homesafe_release import _pb_bytes as pb, _pb_varint

PACKAGE = "private.example"
ABI = "arm64-v8a"
LIB = "lib/arm64-v8a/libprivate.so"
CERT = b"Signer #1 certificate SHA-256 digest: " + b"a" * 64 + b"\n"
BASE = b"package: name='private.example' versionCode='7' versionName='3'\n"
LAUNCHER = b"launchable-activity: name='private.Main'\n"


def zipped(entries):
    data = io.BytesIO()
    with ZipFile(data, "w") as archive, warnings.catch_warnings():
        warnings.filterwarnings("ignore", "Duplicate name", UserWarning)
        for path, value in entries:
            archive.writestr(path, value)
    return data.getvalue()


def device(configs=("en", "arm64_v8a"), *, master=True, lib=LIB, payload=b"elf",
           missing=None, extra=(), inner=(), toc=None):
    apk_set = pb(1, pb(1, "base"))
    files = []
    for suffix in (("master",) if master else ()) + configs:
        path = f"splits/base-{suffix}.apk"
        metadata = _pb_varint(2, 1) if suffix == "master" else pb(1, "config." + suffix)
        apk_set += pb(2, pb(2, path) + pb(3, metadata))
        if suffix != missing:
            entries = [("AndroidManifest.xml", suffix.encode()), *inner]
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
        self.assertEqual(self.sdk.call_count, 12)
        small = device(("en",))
        self.assertEqual(self.compare(small, small, None), 2)
        self.assertEqual(self.sdk.call_count, 8)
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

    def test_sdk_failures_signer_and_manifest_drift_are_redacted(self):
        for index, output in (
            (1, b""), (1, CERT.replace(b"#1", b"#2")), (1, CERT + CERT), (3, CERT.replace(b"a" * 64, b"b" * 64)),
            (7, CERT.replace(b"a" * 64, b"c" * 64)), (8, BASE), (8, BASE + BASE + LAUNCHER),
            (8, BASE + LAUNCHER.replace(b"Main", b"Other")),
            (8, BASE.replace(b"7", b"8") + LAUNCHER),
            (8, BASE.replace(b"example", b"other") + LAUNCHER),
            (10, BASE), (10, BASE.rstrip() + b" split='config.de'"),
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
