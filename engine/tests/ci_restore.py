#!/usr/bin/env python3
"""Verify a CI restore, or compare two binaries with separately primed local action caches."""
import argparse
import hashlib
import json
import os
from pathlib import Path
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
import time


def sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def compare(project, binaries, command, pairs):
    env = dict(os.environ, CI="true")
    env.pop("TANDOOR_REMOTE_CACHE_URL", None)
    rows = []
    reference = None

    def build(label, phase):
        nonlocal reference
        with TemporaryDirectory(prefix="tandoor-ci-restore-") as tmp:
            out = Path(tmp).resolve()
            env.update(TANDOOR_OUT=str(out), TANDOOR_CACHE="off" if phase == "reference" else "on")
            start = time.monotonic()
            run = subprocess.run([binaries[label], *command], cwd=project, env=env,
                                 text=True, stdout=subprocess.PIPE)
            ms = round(1000 * (time.monotonic() - start), 2)
            if run.returncode:
                raise RuntimeError(run.stdout[-2000:])
            report = json.loads(run.stdout)
            artifacts = {k: (project / report[k]).resolve() for k in ("jar", "aar", "apk") if report.get(k)}
            if not report["ok"] or len(artifacts) != 1:
                raise ValueError("Expected a successful, single-output library or app build")
            if "apk" in artifacts and not report["signed"]:
                raise ValueError("Expected a signed APK")
            if any(not p.is_relative_to(out) for p in artifacts.values()):
                raise ValueError("Artifact was built outside the fresh output directory")
            hashes = {k: sha(p) for k, p in artifacts.items()}
            if reference is None:
                reference = hashes
            if hashes != reference:
                raise ValueError(f"{phase} {label} output mismatch: {hashes} != {reference}")
            restored = [s["step"] for s in report["steps"] if s["why"] == "restored from the action cache"]
            if phase == "measure" and not any(s.endswith((" kotlin", " javac")) for s in restored):
                raise ValueError("No compiler action cache hit in a measured build")
            worker = any(out.rglob("worker.pid"))
            rows.append(dict(binary=label, phase=phase, ms=ms, restored=len(restored), worker=worker))
            print(label, phase, ms, "ms", len(restored), "restored, worker", worker, flush=True)

    build(next(iter(binaries)), "reference")
    for label in binaries:
        build(label, "prime")
    for pair in range(pairs):
        for label in (list(binaries) if pair % 2 == 0 else reversed(binaries)):
            build(label, "measure")
    return dict(command=command, artifacts=reference, binaries={k: sha(v) for k, v in binaries.items()},
                runs=rows, median_ms={k: median(r["ms"] for r in rows if r["binary"] == k
                                                and r["phase"] == "measure") for k in binaries})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path, nargs="?", help="omit for a single-binary restore check")
    parser.add_argument("after", type=Path)
    parser.add_argument("project", type=Path)
    parser.add_argument("module")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--target", choices=("jvm", "android"))
    group.add_argument("--variant")
    parser.add_argument("--pairs", type=int, choices=(1, 2, 4, 8), default=4)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    cmd = ["build", args.module, "--once", "--locked", "--offline", "--json"]
    cmd.extend(["--target", args.target] if args.target else ["--variant", args.variant])
    paths = {k: getattr(args, k).resolve(strict=True) for k in ("before", "after") if getattr(args, k)}
    result = compare(args.project.resolve(strict=True), paths, cmd, args.pairs)
    print(result["median_ms"])
    args.out.write_text(json.dumps(result, indent=2) + "\n")
