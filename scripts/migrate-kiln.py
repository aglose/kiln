"""Rename tracked project files without rewriting their contents. Dry run by default."""
import argparse
import os
from pathlib import Path
import subprocess


def migrate(root, apply=False, reverse=False):
    src, dst = ("tandoor", "kiln") if reverse else ("kiln", "tandoor")
    if not (root / (src + ".xdl")).is_file():
        raise ValueError(f"Run from a project with {src}.xdl")
    names = subprocess.check_output(["git", "ls-files", "-z", "--", "*.xdl", "*.lock"], cwd=root)
    files = [root / os.fsdecode(n) for n in names.split(b"\0") if n]
    moves = []
    for path in files:
        if path.name in (dst + ".xdl", dst + ".lock"):
            raise ValueError(f"Mixed project names at {path}")
        if path.name not in (src + ".xdl", src + ".lock"):
            continue
        target = path.with_name(dst + path.suffix)
        if path.is_symlink() or not path.is_file() or os.path.lexists(target):
            raise ValueError(f"Missing, linked or conflicting path at {path}")
        moves.append((path, target))
    if not any(p == root / (src + ".xdl") for p, _ in moves):
        raise ValueError("Root project file must be tracked")
    done = []
    try:
        for old, new in moves:
            print(f"{old} -> {new}")
            if apply:
                os.link(old, new)
                done.append((old, new))
                old.unlink()
    except BaseException:
        for old, new in reversed(done):
            if not os.path.lexists(old):
                os.link(new, old)
            if old.samefile(new):
                new.unlink()
        raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--reverse", action="store_true")
    args = parser.parse_args()
    try:
        migrate(Path.cwd(), args.apply, args.reverse)
    except (OSError, ValueError) as error:
        parser.error(str(error))
