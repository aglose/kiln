"""Exercise the archive, checksum bundle, and signature checks used for releases."""
import hashlib
from io import BytesIO
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock

from verify_archive import (
    main,
    verify,
    verify_checksum_bundle,
    verify_signature,
    write_checksum_bundle,
)


class Download(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.version = "v1.2.3"
        self.commit = "a" * 40
        self.platform = "linux-x64"
        self.name = f"tandoor-{self.version}-{self.platform}"
        self.archive = self.root / (self.name + ".tar.gz")

    def package(self, platform=None, mode=0o755, kind=tarfile.REGTYPE, extra=False, write_single_sum=True):
        platform = platform or self.platform
        name = f"tandoor-{self.version}-{platform}"
        archive = self.root / f"{name}.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            directory = tarfile.TarInfo(name)
            directory.type = tarfile.DIRTYPE
            tar.addfile(directory)
            files = {
                "COMMIT": (self.commit + "\n").encode(),
                "VERSION": (self.version + "\n").encode(),
                "LICENSE": (Path(__file__).resolve().parents[2] / "LICENSE").read_bytes(),
                "tandoor": f"executable-{platform}".encode(),
            }
            if extra:
                files["unexpected"] = b"extra"
            for entry_name, data in files.items():
                entry = tarfile.TarInfo(f"{name}/{entry_name}")
                if entry_name == "tandoor":
                    entry.mode, entry.type = mode, kind
                    if kind == tarfile.SYMTYPE:
                        entry.linkname = "VERSION"
                        data = b""
                entry.size = len(data)
                tar.addfile(entry, BytesIO(data))
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        if write_single_sum:
            (self.root / "SHA256SUMS").write_text(f"{checksum}  {archive.name}\n", encoding="utf-8")
        return archive, checksum

    def check(self):
        verify(self.root, self.platform, self.version, self.commit)

    def test_source_and_digest(self):
        self.package()
        self.check()
        with self.assertRaisesRegex(ValueError, "COMMIT"):
            verify(self.root, self.platform, self.version, "b" * 40)
        self.archive.write_bytes(b"incomplete")
        with self.assertRaisesRegex(ValueError, "Checksum"):
            self.check()

    def test_per_archive_sha256_sidecar_fallback(self):
        archive, checksum = self.package(write_single_sum=False)
        (self.root / f"{archive.name}.sha256").write_text(f"{checksum}  {archive.name}\n", encoding="utf-8")
        self.check()
        (self.root / f"{archive.name}.sha256").write_text(f"{'0' * 64}  {archive.name}\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Checksum"):
            self.check()

    def test_invalid_archives_with_consistent_checksums(self):
        for args in ({"mode": 0o644}, {"kind": tarfile.SYMTYPE}, {"extra": True}):
            with self.subTest(args=args), self.assertRaises(ValueError):
                self.package(**args)
                self.check()

    def test_checksum_bundle_write_and_verify(self):
        linux_archive, linux_sum = self.package("linux-x64", write_single_sum=False)
        macos_archive, macos_sum = self.package("macos-arm64", write_single_sum=False)

        # Intentionally pass unsorted order; bundle output must be sorted and reproducible.
        bundle = write_checksum_bundle(self.root, [macos_archive.name, linux_archive.name])
        self.assertEqual(bundle, self.root / "SHA256SUMS.txt")
        self.assertEqual(
            bundle.read_text(encoding="utf-8"),
            f"{linux_sum}  {linux_archive.name}\n{macos_sum}  {macos_archive.name}\n",
        )

        digests = verify_checksum_bundle(
            self.root,
            bundle,
            expected_archives=[macos_archive.name, linux_archive.name],
        )
        self.assertEqual(digests, {linux_archive.name: linux_sum, macos_archive.name: macos_sum})

        verify(self.root, "linux-x64", self.version, self.commit, checksums=bundle)
        verify(self.root, "macos-arm64", self.version, self.commit, checksums=bundle)

        # Exercise CLI --write-bundle and --bundle round-trip.
        cli_bundle = self.root / "CLI_SHA256SUMS.txt"
        main(["--write-bundle", str(cli_bundle), str(macos_archive), str(linux_archive)])
        self.assertEqual(cli_bundle.read_text(encoding="utf-8"), bundle.read_text(encoding="utf-8"))
        main([
            "--bundle", str(cli_bundle),
            "--dir", str(self.root),
            "--expect", linux_archive.name,
            "--expect", macos_archive.name,
        ])

    def test_checksum_bundle_rejects_tampering_and_malformed_bundles(self):
        linux_archive, linux_sum = self.package("linux-x64", write_single_sum=False)
        macos_archive, macos_sum = self.package("macos-arm64", write_single_sum=False)
        bundle = write_checksum_bundle(self.root, [linux_archive.name, macos_archive.name])

        # Missing expected entry.
        with self.assertRaisesRegex(ValueError, "do not match expected"):
            verify_checksum_bundle(self.root, bundle, expected_archives=[linux_archive.name])

        # Tampered checksum in SHA256SUMS.txt.
        tampered_sum = ("0" if linux_sum[0] != "0" else "1") + linux_sum[1:]
        bundle.write_text(f"{tampered_sum}  {linux_archive.name}\n{macos_sum}  {macos_archive.name}\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Checksum mismatch"):
            verify_checksum_bundle(self.root, bundle)

        # Unsorted entries rejected for reproducibility.
        bundle.write_text(f"{macos_sum}  {macos_archive.name}\n{linux_sum}  {linux_archive.name}\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "sorted"):
            verify_checksum_bundle(self.root, bundle)

        # Duplicate, path traversal, malformed, and empty bundles rejected.
        for label, bad_text in [
            ("empty", ""),
            ("no_newline", f"{linux_sum}  {linux_archive.name}"),
            ("duplicate", f"{linux_sum}  {linux_archive.name}\n{linux_sum}  {linux_archive.name}\n"),
            ("traversal", f"{linux_sum}  ../{linux_archive.name}\n"),
            ("bad_hex", f"not-a-sha256  {linux_archive.name}\n"),
            ("missing_file", f"{linux_sum}  tandoor-v1.2.3-missing.tar.gz\n"),
        ]:
            with self.subTest(case=label), self.assertRaises(ValueError):
                bundle.write_text(bad_text, encoding="utf-8")
                verify_checksum_bundle(self.root, bundle)

        # Restore valid bundle, then tamper with archive bytes.
        bundle = write_checksum_bundle(self.root, [linux_archive.name, macos_archive.name])
        macos_archive.write_bytes(b"tampered archive")
        with self.assertRaisesRegex(ValueError, "Checksum mismatch"):
            verify_checksum_bundle(self.root, bundle)
        with self.assertRaisesRegex(ValueError, "Checksum mismatch"):
            verify(self.root, "macos-arm64", self.version, self.commit, checksums=bundle)

    @unittest.skipUnless(shutil.which("openssl"), "openssl is required for live crypto signature tests")
    def test_detached_signature_verification_with_openssl(self):
        linux_archive, _ = self.package("linux-x64", write_single_sum=False)
        macos_archive, _ = self.package("macos-arm64", write_single_sum=False)
        bundle = write_checksum_bundle(self.root, [linux_archive.name, macos_archive.name])

        priv = self.root / "signing.pem"
        pub = self.root / "signing.pub.pem"
        other_priv = self.root / "other.pem"
        other_pub = self.root / "other.pub.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", str(priv)],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", str(other_priv)],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["openssl", "pkey", "-in", str(other_priv), "-pubout", "-out", str(other_pub)],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        sig = self.root / "SHA256SUMS.txt.sig"
        subprocess.run(["openssl", "dgst", "-sha256", "-sign", str(priv), "-out", str(sig), str(bundle)], check=True)

        # Valid signature passes through both bundle CLI and verify().
        self.assertEqual(verify_signature(bundle, sig, tool="openssl", public_key=pub), "openssl")
        verify(self.root, "linux-x64", self.version, self.commit, checksums=bundle, sig=sig, sig_tool="openssl", public_key=pub)
        main([
            "--bundle", str(bundle),
            "--expect", linux_archive.name,
            "--expect", macos_archive.name,
            "--sig", str(sig),
            "--sig-tool", "openssl",
            "--public-key", str(pub),
        ])

        # Wrong public key is rejected.
        with self.assertRaisesRegex(ValueError, "OpenSSL signature verification failed"):
            verify_signature(bundle, sig, tool="openssl", public_key=other_pub)

        # Tampered signature bytes are rejected.
        bad_sig = self.root / "bad.sig"
        raw = bytearray(sig.read_bytes())
        raw[0] ^= 0xFF
        bad_sig.write_bytes(bytes(raw))
        with self.assertRaisesRegex(ValueError, "OpenSSL signature verification failed"):
            verify_signature(bundle, bad_sig, tool="openssl", public_key=pub)

        # Tampered bundle after signing is rejected.
        original = bundle.read_text(encoding="utf-8")
        bundle.write_text(original + " ", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "OpenSSL signature verification failed"):
            verify_signature(bundle, sig, tool="openssl", public_key=pub)

    def test_gpg_cosign_and_custom_signature_hooks(self):
        linux_archive, _ = self.package("linux-x64", write_single_sum=False)
        bundle = write_checksum_bundle(self.root, [linux_archive.name])
        asc = self.root / "SHA256SUMS.txt.asc"
        asc.write_text("-----BEGIN PGP SIGNATURE-----\nfake\n-----END PGP SIGNATURE-----\n", encoding="utf-8")
        pub = self.root / "release-key.asc"
        pub.write_text("-----BEGIN PGP PUBLIC KEY BLOCK-----\nfake\n-----END PGP PUBLIC KEY BLOCK-----\n", encoding="utf-8")

        # Empty or missing signature is rejected before invoking any tool.
        empty_sig = self.root / "empty.asc"
        empty_sig.write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "missing or empty"):
            verify_signature(bundle, empty_sig)
        with self.assertRaisesRegex(ValueError, "missing or empty"):
            verify_signature(bundle, self.root / "missing.asc")

        # GPG hook: imports public key into isolated GNUPGHOME and requires VALIDSIG.
        calls = []

        def fake_gpg(cmd, **kwargs):
            calls.append((cmd, kwargs.get("env", {}).get("GNUPGHOME")))
            if "--import" in cmd:
                return subprocess.CompletedProcess(cmd, 0, "", "")
            return subprocess.CompletedProcess(cmd, 0, "[GNUPG:] VALIDSIG DEADBEEF\n", "")

        with mock.patch("verify_archive.subprocess.run", side_effect=fake_gpg):
            self.assertEqual(verify_signature(bundle, asc, public_key=pub), "gpg")
        self.assertEqual(len(calls), 2)
        self.assertIn("--import", calls[0][0])
        self.assertIn("--verify", calls[1][0])
        self.assertTrue(calls[0][1] and calls[0][1] == calls[1][1])

        # GPG exit 0 without VALIDSIG must still fail.
        with mock.patch(
            "verify_archive.subprocess.run",
            return_value=subprocess.CompletedProcess(["gpg"], 0, "[GNUPG:] BADSIG\n", "bad"),
        ):
            with self.assertRaisesRegex(ValueError, "GPG signature verification failed"):
                verify_signature(bundle, asc)

        # Cosign hook: key-based verification.
        cosign_sig = self.root / "SHA256SUMS.txt.sig"
        cosign_sig.write_text("base64sig\n", encoding="utf-8")
        cosign_pub = self.root / "cosign.pub"
        cosign_pub.write_text("-----BEGIN PUBLIC KEY-----\nfake\n-----END PUBLIC KEY-----\n", encoding="utf-8")
        with mock.patch(
            "verify_archive.subprocess.run",
            return_value=subprocess.CompletedProcess(["cosign"], 0, "Verified OK\n", ""),
        ) as run_mock:
            self.assertEqual(
                verify_signature(bundle, cosign_sig, tool="cosign", public_key=cosign_pub),
                "cosign",
            )
            cmd = run_mock.call_args.args[0]
            self.assertEqual(
                cmd,
                ["cosign", "verify-blob", "--signature", str(cosign_sig), "--key", str(cosign_pub), str(bundle)],
            )

        # Cosign keyless bundle requires both identity and OIDC issuer.
        cosign_bundle = self.root / "SHA256SUMS.txt.bundle"
        cosign_bundle.write_text('{"mediaType":"application/vnd.dev.sigstore.bundle+json"}\n', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "requires --public-key or both"):
            verify_signature(bundle, cosign_bundle)
        with mock.patch(
            "verify_archive.subprocess.run",
            return_value=subprocess.CompletedProcess(["cosign"], 0, "Verified OK\n", ""),
        ) as run_mock:
            self.assertEqual(
                verify_signature(
                    bundle,
                    cosign_bundle,
                    cert_identity="https://github.com/aglose/tandoor/.github/workflows/engine-binaries.yml@refs/tags/v1.2.3",
                    cert_oidc_issuer="https://token.actions.githubusercontent.com",
                ),
                "cosign",
            )
            cmd = run_mock.call_args.args[0]
            self.assertIn("--bundle", cmd)
            self.assertIn("--certificate-identity", cmd)
            self.assertIn("--certificate-oidc-issuer", cmd)

        # Missing external tool surfaces clean ValueError.
        with mock.patch("verify_archive.subprocess.run", side_effect=FileNotFoundError):
            with self.assertRaisesRegex(ValueError, "gpg is not installed"):
                verify_signature(bundle, asc)

        # Custom hook command executes without shell and enforces exit status.
        ok_hook = [sys.executable, "-c", "import sys, pathlib; assert pathlib.Path(sys.argv[1]).is_file() and pathlib.Path(sys.argv[2]).is_file()", "{sig}", "{file}"]
        self.assertEqual(verify_signature(bundle, asc, verify_cmd=ok_hook), "custom")
        fail_hook = [sys.executable, "-c", "import sys; sys.exit(1)"]
        with self.assertRaisesRegex(ValueError, "Signature verification failed"):
            verify_signature(bundle, asc, verify_cmd=fail_hook)
