"""Install a verified main-commit CLI. Only a missing release returns 3."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
from urllib.error import HTTPError
from urllib.request import urlopen

REPO = "aglose/tandoor"
WORKFLOW = f"{REPO}/.github/workflows/engine-prebuilt.yml"
NAME = "tandoor-linux-x64"
ENGINE = Path(__file__).resolve().parent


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
    try:
        response = urlopen(f"https://api.github.com/repos/{REPO}/releases/tags/{tag}", timeout=30)
    except HTTPError as error:
        if error.code == 404:
            print(f"No public prebuilt release for {commit}", file=sys.stderr)
            return 3
        raise
    with response:
        release = json.load(response)
    if release["tag_name"] != tag or release["draft"] or not release["prerelease"]:
        raise ValueError("unexpected release metadata")

    url = f"https://github.com/{REPO}/releases/download/{tag}/{NAME}"
    with urlopen(url + ".sha256", timeout=30) as response:
        checksum = response.read(256)
    destination = ENGINE / "target/release"
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination) as directory:
        binary = Path(directory) / NAME
        with urlopen(url, timeout=60) as response, binary.open("wb") as output:
            shutil.copyfileobj(response, output)
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        if checksum != f"{digest}  {NAME}\n".encode() or (sha256 is not None and digest != sha256):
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
                 + (f" {error}" if type(error) is ValueError else ""))
