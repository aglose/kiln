#!/usr/bin/env python3
"""Create a separate five-module Tandoor project from pinned KotlinConf sources."""
import argparse
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

from kotlinconf_android import add_application
from kotlinconf_core import REVISION, ROOT_XDL
from kotlinconf_desktop import add_desktop
from kotlinconf_shared import prepare


def migrate(source, dest, android_builder=None):
    source = source.resolve()
    if dest.exists() or dest.is_symlink() or dest.resolve().is_relative_to(source):
        raise ValueError("Choose a new destination outside the original checkout")
    dest = dest.resolve()
    with TemporaryDirectory(dir=dest.parent) as tmp:
        gradle, tandoor = prepare(source, Path(tmp))
        add_application(gradle, tandoor)
        add_desktop(gradle, tandoor)
        project = ROOT_XDL.replace('"kotlinconf-core"', '"kotlinconf"')
        if android_builder is not None:
            if android_builder != "9.5.3":
                raise ValueError("Unsupported experimental Android builder")
            project = project.replace('tools {', 'tools { androidBuilder "9.5.3",')
            print("Experiment with Android builder 9.5.3. The pinned Gradle project uses 9.3.3.")
        (tandoor / "tandoor.xdl").write_text(project)
        for name in ("LICENSE", "NOTICE"):
            if (gradle / name).is_file():
                shutil.copyfile(gradle / name, tandoor / name)
        (tandoor / "UPSTREAM").write_text(f"https://github.com/JetBrains/kotlinconf-app/tree/{REVISION}\n")
        tandoor.rename(dest)
    print(f"Prepared Android, desktop, shared, UI and core modules in {dest}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--android-builder", choices=["9.5.3"],
                        help="opt in to a different D8/R8 for the Kotlin 2.5 metadata experiment")
    args = parser.parse_args()
    migrate(args.source, args.destination, args.android_builder)
