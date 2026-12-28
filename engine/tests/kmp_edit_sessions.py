#!/usr/bin/env python3
"""Compare fresh shared Kotlin edits in balanced, sequential JVM sessions."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
import time

import kmp
from kmp_shared import BANNER, digest, fixture


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


@contextmanager
def session(root, binary):
    # Keep the executable and source paths identical in both arms. Never
    # overwrite a running executable or start a second compiler for a pair.
    exe = root.parent / "tandoor"
    fresh = shutil.copy2(binary, root.parent / "next")
    os.replace(fresh, exe)
    kmp.TANDOOR = str(exe)
    out = root / ".tandoor"
    workers = set()
    try:
        yield workers
    finally:
        subprocess.run([exe, "stop"], cwd=root, check=True)
        for pid in workers:
            for _ in range(150):
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(.05)
            else:
                raise RuntimeError(f"Worker {pid} did not exit")
        if out.exists():
            shutil.rmtree(out)


def run(root, binaries, pairs, screens=12, mixed=False):
    banner = fixture(root, screens)
    source = BANNER
    if mixed:
        source += '\nclass BannerStyle { data class Color(val name: String) }\n'
    subprocess.run([binaries["after"], "lock", "--offline"], cwd=root, check=True)
    cmd = ["build", ":shared", "--target", "jvm", "--locked", "--offline"]
    out = root / ".tandoor"
    evidence = {}

    def build(i):
        marker = f"revision-{i:03d}"
        banner.write_text(source.replace("revision-000", marker))
        start = time.monotonic()
        report = kmp.tandoor(root, *cmd)
        elapsed = (time.monotonic() - start) * 1000
        step, = [s for s in report["steps"] if s["step"].endswith(" kotlin")]
        assert "restored" not in step["why"], step
        workers.update(int(p.read_text()) for p in out.rglob("worker.pid"))
        pid, = workers
        rss = int(subprocess.check_output(["ps", "-p", str(pid), "-o", "rss="])) / 1024
        state, = out.glob("*/state.json")
        snap = Path(json.loads(state.read_text())["outs"][step["step"]]["snap"])
        names, = out.rglob("names")
        assert names.stat().st_size and snap.name == sha(snap)[:32] + ".snap"
        hashes = dict(jar=digest(Path(report["jar"]), "jvm", marker),
                      snapshot=sha(snap), lookups=sha(names))
        assert evidence.setdefault(i, hashes) == hashes, (i, hashes, evidence[i])
        return round(elapsed, 2), round(rss, 1), "KMP string edit" in step["why"]

    sessions = []
    for pair in range(pairs):
        order = ("before", "after") if pair % 4 in (0, 3) else ("after", "before")
        for label in order:
            with session(root, binaries[label]) as workers:
                build(0)
                build(1)
                times, memory, isolated = [], [], []
                for i in range(2, 66):
                    ms, rss, single = build(i)
                    times.append(ms)
                    memory.append(rss)
                    isolated.append(single)
                    if i - 1 in (8, 32, 64):
                        tag = f"unresolvedAfterEdit{i - 1}"
                        valid = banner.read_text()
                        banner.write_text(valid + f"\nfun broken(): String = {tag}()\n")
                        error = kmp.tandoor(root, *cmd, ok=False)
                        assert tag in str(error) and "unresolved reference" in str(error).lower(), error
                        banner.write_text(valid)
                sessions.append(dict(binary=label, cli_ms=times, rss_mib=memory, isolated=isolated))
                print(f"Pair {pair + 1}, {label} median {median(times):.2f} ms", flush=True)

    # One empty-output reference per distinct edit. Restart the baseline
    # worker every eight revisions and reverse the edit order within each set.
    assert len({h["jar"] for h in evidence.values()}) == 66
    for first in range(2, 66, 8):
        with session(root, binaries["before"]) as workers:
            for i in reversed(range(first, first + 8)):
                if out.exists():
                    shutil.rmtree(out)
                build(i)
    return dict(screens=screens, mixed=mixed, sessions=sessions, sha256_by_revision=evidence)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--pairs", type=int, choices=(2, 4, 8), default=8)
    parser.add_argument("--screens", type=int, choices=(12, 64), default=12)
    parser.add_argument("--mixed", action="store_true", help="Include unchanged sibling classes in the edited file")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    binaries = {k: getattr(args, k).resolve(strict=True) for k in ("before", "after")}
    os.environ.update(TANDOOR_THREADS="1", TANDOOR_HEAP="640m", TANDOOR_CACHE="off",
                      TANDOOR_JAVA_OPTIONS="-XX:ActiveProcessorCount=1")
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(key, None)
    with TemporaryDirectory(prefix="tandoor-edit-sessions-") as tmp:
        data = run(Path(tmp).resolve() / "app", binaries, args.pairs, args.screens, args.mixed)
    data["binaries"] = {label: sha(path) for label, path in binaries.items()}
    for label in binaries:
        times = [ms for row in data["sessions"] if row["binary"] == label for ms in row["cli_ms"]]
        print(f"{label} median of {len(times)} edits {median(times):.2f} ms")
    args.out.write_text(json.dumps(data, indent=2) + "\n")
