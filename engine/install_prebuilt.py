"""Install a verified main-commit CLI. Only a missing release returns 3."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import urlopen

REPO = "aglose/tandoor"
WORKFLOW = f"{REPO}/.github/workflows/engine-prebuilt.yml"
NAME = "tandoor-linux-x64"
ENGINE = Path(__file__).resolve().parent


def fetch(url, limit=None):
    """Read a small file or the binary. Only a server or network error is worth another try."""
    for left in (2, 1, 0):
        try:
            with urlopen(url, timeout=60) as response:
                return response.read(limit)
        except URLError as error:
            if not left or (isinstance(error, HTTPError) and error.code < 500):
                raise
            time.sleep(2)


def release_checksum(commit, tag):
    """The checksum line of a published release, or None if there is no such release.

    This lookup is anonymous. Hosted runners share addresses and with them its
    limit of 60 requests an hour, so CI should pin the digest and never get here.
    """
    try:
        release = json.loads(fetch(f"https://api.github.com/repos/{REPO}/releases/tags/{tag}"))
    except HTTPError as error:
        if error.code == 404:
            print(f"No public prebuilt release for {commit}", file=sys.stderr)
            return None
        raise
    if release["tag_name"] != tag or release["draft"] or not release["prerelease"]:
        raise ValueError("unexpected release metadata")
    return fetch(f"https://github.com/{REPO}/releases/download/{tag}/{NAME}.sha256", 256)


def install(commit, sha256=None):
    if not re.fullmatch("[0-9a-f]{40}", commit):
        raise ValueError("expected a full lowercase Git commit")
    if sha256 is not None and not re.fullmatch("[0-9a-f]{64}", sha256):
        raise ValueError("invalid SHA-256 pin")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ENGINE, text=True).strip()
    if head != commit:
        raise ValueError("Tandoor checkout differs from pinned commit")
    if (platform.system(), platform.machine()) != ("Linux", "x86_64"):
        raise ValueError("requires Linux x86_64")

    tag = f"engine-{commit}"
    # A pinned digest already says which bytes to expect.
    checksum = f"{sha256}  {NAME}\n".encode() if sha256 else release_checksum(commit, tag)
    if checksum is None:
        return 3
    destination = ENGINE / "target/release"
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination) as directory:
        binary = Path(directory) / NAME
        binary.write_bytes(fetch(f"https://github.com/{REPO}/releases/download/{tag}/{NAME}"))
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        if checksum != f"{digest}  {NAME}\n".encode():
            raise ValueError("prebuilt SHA-256 mismatch")
        subprocess.run([
            "gh", "attestation", "verify", str(binary), "--repo", REPO,
            "--signer-workflow", WORKFLOW, "--source-ref", "refs/heads/main",
            "--source-digest", commit, "--deny-self-hosted-runners",
        ], check=True)
        binary.chmod(0o755)
        os.replace(binary, destination / "tandoor")
    print(f"Installed {NAME} from {commit} (sha256 {digest})")
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("commit")
    parser.add_argument("--sha256", help="also require this independently pinned binary digest")
    args = parser.parse_args()
    try:
        sys.exit(install(args.commit, args.sha256))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        # Avoid logging redirected download URLs or credential-bearing exceptions.
        sys.exit(f"Prebuilt installation failed ({type(error).__name__})"
                 + (f" {error}" if type(error) is ValueError else f" {error.code}" if isinstance(error, HTTPError) else ""))
