#!/usr/bin/env python3
"""Create a separate five-module Kiln project from pinned KotlinConf sources."""
import argparse
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

from kotlinconf_android import add_application
from kotlinconf_core import REVISION
from kotlinconf_desktop import add_desktop
from kotlinconf_shared import prepare


def migrate(source, dest):
    source = source.resolve()
    if dest.exists() or dest.is_symlink() or dest.resolve().is_relative_to(source):
        raise ValueError("Choose a new destination outside the original checkout")
    dest = dest.resolve()
    with TemporaryDirectory(dir=dest.parent) as tmp:
        gradle, kiln = prepare(source, Path(tmp))
        add_application(gradle, kiln)
        add_desktop(gradle, kiln)
        for name in ("LICENSE", "NOTICE"):
            if (gradle / name).is_file():
                shutil.copyfile(gradle / name, kiln / name)
        (kiln / "UPSTREAM").write_text(f"https://github.com/JetBrains/kotlinconf-app/tree/{REVISION}\n")
        kiln.rename(dest)
    print(f"Prepared Android, desktop, shared, UI and core modules in {dest}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    migrate(args.source, args.destination)
