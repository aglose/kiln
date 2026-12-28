"""Verify Tandoor downloads, SHA-256 checksum bundles, and optional detached signatures."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory


VERSION_RE = re.compile(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}")
COMMIT_RE = re.compile(r"[0-9a-f]{40}")
CHECKSUM_LINE_RE = re.compile(r"^([0-9a-f]{64})  ([^\n\r/\\]+)$")


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _validate_basename(name):
    if not name or name in (".", "..") or "/" in name or "\\" in name:
        raise ValueError(f"Invalid archive filename in checksum bundle: {name!r}")
    return name


def write_checksum_bundle(folder, archives, output=None):
    """Write a reproducible, filename-sorted SHA256SUMS.txt bundle."""
    folder = Path(folder)
    names = sorted({_validate_basename(Path(a).name) for a in archives})
    if not names:
        raise ValueError("Checksum bundle requires at least one archive")
    lines = []
    for name in names:
        path = folder / name
        if not path.is_file():
            raise ValueError(f"Archive missing for checksum bundle: {path}")
        lines.append(f"{sha256_file(path)}  {name}\n")
    dest = Path(output) if output is not None else folder / "SHA256SUMS.txt"
    dest.write_text("".join(lines), encoding="utf-8")
    return dest


def parse_checksum_bundle(text):
    """Parse and strictly validate a canonical SHA256SUMS.txt bundle."""
    if not text or not text.endswith("\n"):
        raise ValueError("Checksum bundle must be non-empty and end with a newline")
    entries = []
    seen = set()
    for line in text.splitlines():
        match = CHECKSUM_LINE_RE.fullmatch(line)
        if not match:
            raise ValueError(f"Malformed checksum line: {line!r}")
        digest, name = match.groups()
        _validate_basename(name)
        if name in seen:
            raise ValueError(f"Duplicate entry in checksum bundle: {name}")
        seen.add(name)
        entries.append((digest, name))
    names = [name for _, name in entries]
    if names != sorted(names):
        raise ValueError("Checksum bundle entries must be sorted by filename")
    return entries


def verify_checksum_bundle(folder, bundle_path, expected_archives=None):
    """Verify every archive listed in SHA256SUMS.txt matches its SHA-256 digest."""
    folder = Path(folder)
    bundle_path = Path(bundle_path)
    if not bundle_path.is_file():
        raise ValueError(f"Missing checksum bundle: {bundle_path}")
    entries = parse_checksum_bundle(bundle_path.read_text(encoding="utf-8"))
    if expected_archives is not None:
        expected = sorted({_validate_basename(Path(name).name) for name in expected_archives})
        actual = [name for _, name in entries]
        if actual != expected:
            raise ValueError(f"Checksum bundle entries {actual} do not match expected {expected}")
    digests = {}
    for expected_digest, name in entries:
        target = folder / name
        if not target.is_file():
            raise ValueError(f"Missing archive listed in checksum bundle: {name}")
        actual_digest = sha256_file(target)
        if actual_digest != expected_digest:
            raise ValueError(f"Checksum mismatch for {name}")
        digests[name] = actual_digest
    return digests


def detect_signature_tool(signature, tool="auto", *, cosign_hint=False):
    if tool != "auto":
        if tool not in ("gpg", "cosign", "openssl"):
            raise ValueError(f"Unsupported signature tool: {tool}")
        return tool
    name = Path(signature).name.lower()
    if name.endswith((".asc", ".gpg")):
        return "gpg"
    if name.endswith((".bundle", ".cosign")):
        return "cosign"
    if name.endswith(".sig"):
        return "cosign" if cosign_hint else "gpg"
    raise ValueError(f"Cannot infer signature tool from {signature}; pass --sig-tool")


def verify_signature(
    target,
    signature,
    *,
    tool="auto",
    public_key=None,
    cert=None,
    cert_identity=None,
    cert_oidc_issuer=None,
    verify_cmd=None,
):
    """Verify a detached signature for target using GPG, Cosign, OpenSSL, or a custom hook."""
    target = Path(target)
    signature = Path(signature)
    if not target.is_file():
        raise ValueError(f"Signed target does not exist: {target}")
    if not signature.is_file() or signature.stat().st_size == 0:
        raise ValueError(f"Detached signature is missing or empty: {signature}")

    if verify_cmd is not None:
        key_str = str(public_key) if public_key is not None else ""
        cmd = [
            token.replace("{file}", str(target)).replace("{sig}", str(signature)).replace("{key}", key_str)
            for token in verify_cmd
        ]
        if not any("{file}" in token or "{sig}" in token for token in verify_cmd):
            cmd.extend([str(signature), str(target)])
        try:
            res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        except FileNotFoundError as exc:
            raise ValueError(f"Signature verifier not found: {cmd[0]}") from exc
        if res.returncode != 0:
            detail = (res.stderr or res.stdout).strip()
            raise ValueError(f"Signature verification failed: {detail}")
        return "custom"

    resolved = detect_signature_tool(
        signature,
        tool,
        cosign_hint=bool(cert or cert_identity or cert_oidc_issuer),
    )

    if resolved == "gpg":
        try:
            if public_key is not None:
                key_path = Path(public_key)
                if not key_path.is_file():
                    raise ValueError(f"Public key does not exist: {key_path}")
                with TemporaryDirectory() as gnupg_dir:
                    os.chmod(gnupg_dir, 0o700)
                    env = {**os.environ, "GNUPGHOME": gnupg_dir}
                    imp = subprocess.run(
                        ["gpg", "--batch", "--import", str(key_path)],
                        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env,
                    )
                    if imp.returncode != 0:
                        raise ValueError(f"Failed to import GPG public key: {(imp.stderr or imp.stdout).strip()}")
                    res = subprocess.run(
                        ["gpg", "--batch", "--status-fd", "1", "--verify", str(signature), str(target)],
                        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env,
                    )
            else:
                res = subprocess.run(
                    ["gpg", "--batch", "--status-fd", "1", "--verify", str(signature), str(target)],
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                )
        except FileNotFoundError as exc:
            raise ValueError("gpg is not installed") from exc
        if res.returncode != 0 or "[GNUPG:] VALIDSIG " not in res.stdout:
            detail = (res.stderr or res.stdout).strip()
            raise ValueError(f"GPG signature verification failed for {target.name}: {detail}")
        return "gpg"

    if resolved == "cosign":
        cmd = ["cosign", "verify-blob"]
        if signature.name.lower().endswith(".bundle"):
            cmd.extend(["--bundle", str(signature)])
        else:
            cmd.extend(["--signature", str(signature)])
        if public_key is not None:
            key_path = Path(public_key)
            if not key_path.is_file():
                raise ValueError(f"Public key does not exist: {key_path}")
            cmd.extend(["--key", str(key_path)])
        else:
            if not cert_identity or not cert_oidc_issuer:
                raise ValueError("Cosign verification requires --public-key or both --cert-identity and --cert-oidc-issuer")
            if cert is not None:
                cert_path = Path(cert)
                if not cert_path.is_file():
                    raise ValueError(f"Cosign certificate does not exist: {cert_path}")
                cmd.extend(["--certificate", str(cert_path)])
            cmd.extend(["--certificate-identity", cert_identity, "--certificate-oidc-issuer", cert_oidc_issuer])
        cmd.append(str(target))
        try:
            res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        except FileNotFoundError as exc:
            raise ValueError("cosign is not installed") from exc
        if res.returncode != 0:
            detail = (res.stderr or res.stdout).strip()
            raise ValueError(f"Cosign signature verification failed for {target.name}: {detail}")
        return "cosign"

    # openssl
    if public_key is None:
        raise ValueError("OpenSSL signature verification requires --public-key")
    key_path = Path(public_key)
    if not key_path.is_file():
        raise ValueError(f"Public key does not exist: {key_path}")
    try:
        res = subprocess.run(
            ["openssl", "dgst", "-sha256", "-verify", str(key_path), "-signature", str(signature), str(target)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
    except FileNotFoundError as exc:
        raise ValueError("openssl is not installed") from exc
    if res.returncode != 0:
        detail = (res.stderr or res.stdout).strip()
        raise ValueError(f"OpenSSL signature verification failed for {target.name}: {detail}")
    return "openssl"


def verify(
    folder,
    platform,
    version,
    commit,
    *,
    checksums=None,
    sig=None,
    sig_tool="auto",
    public_key=None,
    cert=None,
    cert_identity=None,
    cert_oidc_issuer=None,
    sig_target="auto",
    verify_cmd=None,
):
    folder = Path(folder)
    if version and not VERSION_RE.fullmatch(version):
        raise ValueError("Expected a stable version tag such as v1.2.3")
    if platform not in ("linux-x64", "macos-arm64") or not COMMIT_RE.fullmatch(commit):
        raise ValueError("Invalid platform or commit")
    name = "-".join(filter(None, ("tandoor", version, platform)))
    archive = folder / f"{name}.tar.gz"
    checksum = sha256_file(archive)

    bundle_path = Path(checksums) if checksums is not None else None
    if bundle_path is not None:
        digests = verify_checksum_bundle(folder, bundle_path)
        if archive.name not in digests or digests[archive.name] != checksum:
            raise ValueError(f"Checksum mismatch for {archive.name}")
    else:
        sum_file = folder / "SHA256SUMS"
        if not sum_file.is_file():
            alt = folder / f"{archive.name}.sha256"
            if alt.is_file():
                sum_file = alt
        if sum_file.read_text(encoding="utf-8") != f"{checksum}  {archive.name}\n":
            raise ValueError(f"Checksum mismatch for {archive.name}")

    expected = {
        "VERSION": (version or "snapshot").encode() + b"\n",
        "COMMIT": commit.encode() + b"\n",
        "LICENSE": (Path(__file__).resolve().parents[2] / "LICENSE").read_bytes(),
    }
    with tarfile.open(archive, "r:gz") as bundle:
        members = {m.name: m for m in bundle}
        paths = {name, f"{name}/tandoor", *(f"{name}/{key}" for key in expected)}
        if len(bundle.getmembers()) != len(paths) or members.keys() != paths:
            raise ValueError(f"Unexpected archive entries in {archive.name}")
        if not members[name].isdir() or not all(m.isfile() for k, m in members.items() if k != name):
            raise ValueError("Archive contains links or special files")
        cli = members[f"{name}/tandoor"]
        if not cli.mode & 0o100 or not cli.size:
            raise ValueError("Missing executable")
        for key, content in expected.items():
            if bundle.extractfile(f"{name}/{key}").read() != content:
                raise ValueError(f"{key} does not match the checkout")

    if sig is not None:
        if sig_target not in ("auto", "archive", "bundle"):
            raise ValueError(f"Invalid sig_target: {sig_target}")
        if sig_target == "bundle" or (sig_target == "auto" and bundle_path is not None):
            if bundle_path is None:
                raise ValueError("--sig-target bundle requires --checksums")
            signed_path = bundle_path
        else:
            signed_path = archive
        verify_signature(
            signed_path,
            sig,
            tool=sig_tool,
            public_key=public_key,
            cert=cert,
            cert_identity=cert_identity,
            cert_oidc_issuer=cert_oidc_issuer,
            verify_cmd=verify_cmd,
        )

    print(f"Verified {archive.name} at {commit}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write-bundle", type=Path, help="Write a sorted SHA256SUMS.txt bundle for the given archives")
    parser.add_argument("--bundle", type=Path, help="Verify a SHA256SUMS.txt checksum bundle")
    parser.add_argument("--dir", type=Path, help="Directory containing archives referenced by --bundle (defaults to bundle parent)")
    parser.add_argument("--expect", action="append", help="Expected archive basename in --bundle (repeatable)")
    parser.add_argument("--checksums", type=Path, help="Verify single archive against a SHA256SUMS.txt bundle")
    parser.add_argument("--sig", type=Path, help="Detached signature file (.asc, .sig, .bundle) to verify")
    parser.add_argument("--sig-tool", choices=("auto", "gpg", "cosign", "openssl"), default="auto")
    parser.add_argument("--sig-target", choices=("auto", "archive", "bundle"), default="auto")
    parser.add_argument("--public-key", type=Path, help="Public key file for GPG, Cosign, or OpenSSL verification")
    parser.add_argument("--cert", type=Path, help="Certificate file for keyless Cosign verification")
    parser.add_argument("--cert-identity", help="Expected OIDC certificate identity for keyless Cosign verification")
    parser.add_argument("--cert-oidc-issuer", help="Expected OIDC issuer URL for keyless Cosign verification")
    parser.add_argument("args", nargs="*", help="Positional arguments: <folder> <platform> <version> <commit> (or archive paths with --write-bundle)")
    parsed = parser.parse_args(argv)

    if parsed.write_bundle is not None:
        if not parsed.args:
            parser.error("--write-bundle requires at least one archive path")
        archive_paths = [Path(p) for p in parsed.args]
        parents = {p.resolve().parent for p in archive_paths}
        if len(parents) != 1:
            parser.error("All archives passed to --write-bundle must reside in the same directory")
        folder = next(iter(parents))
        out = write_checksum_bundle(folder, [p.name for p in archive_paths], output=parsed.write_bundle)
        print(f"Wrote {out}")
        return

    if parsed.bundle is not None:
        if parsed.args:
            parser.error("--bundle does not take positional arguments")
        folder = parsed.dir if parsed.dir is not None else parsed.bundle.parent
        digests = verify_checksum_bundle(folder, parsed.bundle, expected_archives=parsed.expect)
        if parsed.sig is not None:
            verify_signature(
                parsed.bundle,
                parsed.sig,
                tool=parsed.sig_tool,
                public_key=parsed.public_key,
                cert=parsed.cert,
                cert_identity=parsed.cert_identity,
                cert_oidc_issuer=parsed.cert_oidc_issuer,
            )
        print(f"Verified {len(digests)} entries in {parsed.bundle.name}")
        return

    if len(parsed.args) != 4:
        parser.error("Expected <folder> <platform> <version> <commit>, or use --bundle / --write-bundle")
    folder, platform, version, commit = parsed.args
    verify(
        Path(folder),
        platform,
        version,
        commit,
        checksums=parsed.checksums,
        sig=parsed.sig,
        sig_tool=parsed.sig_tool,
        public_key=parsed.public_key,
        cert=parsed.cert,
        cert_identity=parsed.cert_identity,
        cert_oidc_issuer=parsed.cert_oidc_issuer,
        sig_target=parsed.sig_target,
    )


if __name__ == "__main__":
    main()
