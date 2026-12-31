"""On a hosted runner: a package from sdk_packages.py has the same files, links and permissions as one from sdkmanager, which knows it too.

    sdk_packages_compare.py PACKAGE...
"""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import sdk_packages as own

SDK = Path(os.environ["ANDROID_HOME"])


def tree(folder):
    """All but package.xml, whose namespaces sdkmanager names in its own way."""
    found = {}
    for path in folder.rglob("*"):
        name, mode = str(path.relative_to(folder)), oct(path.lstat().st_mode)
        found[name] = (mode, os.readlink(path) if path.is_symlink() else "" if path.is_dir() else hashlib.sha256(path.read_bytes()).hexdigest())
    del found["package.xml"]
    return found


def main(packages):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("this replaces packages of the SDK, so it only runs on a hosted runner")
    for package in packages:
        place, found = SDK.joinpath(*package.split(";")), []
        for install in (own.sdkmanager, lambda root, wanted: own.install(wanted, root)):
            shutil.rmtree(place, ignore_errors=True)
            install(SDK, [package])
            found.append(tree(place))
        theirs, ours = found
        if different := sorted(n for n in theirs.keys() | ours.keys() if theirs.get(n) != ours.get(n)):
            sys.exit(f"{package}: {len(different)} of {len(theirs)} files differ, such as {different[:5]}")
        print(f"{package}: {len(ours)} files and folders are the same")
        listed = subprocess.run([SDK / "cmdline-tools/latest/bin/sdkmanager", "--list_installed"], check=True, stdout=subprocess.PIPE, text=True).stdout
        if package not in listed:
            sys.exit(f"sdkmanager does not know that {package} is installed")


if __name__ == "__main__":
    main(sys.argv[1:])
