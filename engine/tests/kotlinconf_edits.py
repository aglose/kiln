#!/usr/bin/env python3
"""Alternate two warm Tandoor binaries on fresh KotlinConf edits, verifying every APK."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import platform
from statistics import median
import subprocess
from tempfile import TemporaryDirectory

from duckduckgo_profile import measure, require_same_apk, server, sha256
from kotlinconf_core import REVISION
from kotlinconf_migrate import migrate
from kotlinconf_profile import APP, ASSET, MESSAGE, SOURCE, verify


def evidence(out):
    """Both trees have equal-length names. Only generated file paths need normalization."""
    base = out / "debug/app/shared"
    lookup = (base / "names").read_bytes()
    if not lookup:
        raise ValueError("Missing lookup evidence")
    normalized = lookup.replace(os.fsencode(out), b"@out")
    classes = {str(f.relative_to(base)): sha256(f) for f in (base / "kotlin").rglob("*") if f.is_file()}
    if not classes:
        raise ValueError("No shared Kotlin outputs")
    return dict(lookups=hashlib.sha256(normalized).hexdigest(),
                classes=hashlib.sha256(json.dumps(classes, sort_keys=True).encode()).hexdigest())


def run(root, binaries, rounds):
    path = os.environ["PATH"]
    subprocess.run([binaries[0], "lock", APP, "--variant", "debug", "--offline"], cwd=root, check=True)
    file = root / SOURCE
    original = file.read_bytes()
    if original.count(MESSAGE) != 1:
        raise ValueError("Source marker changed")
    asset = (root / ASSET).read_bytes()
    samples = []
    seen = set()

    def start(stack, binary, out):
        try:
            os.environ["PATH"] = str(binary.parent) + os.pathsep + path
            return stack.enter_context(server(root, out))
        finally:
            os.environ["PATH"] = path

    with ExitStack() as stack:
        sessions = [start(stack, binary, root.parent / f"out{i}") for i, binary in enumerate(binaries)]
        for i in range(rounds + 1):
            text = f"MapHandler missing {i - 1:03d}".encode() if i else MESSAGE
            file.write_bytes(original.replace(MESSAGE, text))
            results = []
            for n in ([1, 0] if i % 2 else [0, 1]):
                label = ["before", "after"][n]
                session = sessions[n]
                out = Path(session[1]["TANDOOR_OUT"])
                load = os.getloadavg()[0]
                row = measure(root, session, f"{label} {i}", variant="debug", targets=(APP,))
                apk, = out.rglob("*.apk")
                verify(apk, text, asset)
                step = row["compilers"][":app:shared kotlin"]
                if step["restored"]:
                    raise ValueError("Unexpected history hit on a new edit")
                sample = dict(binary=label, edit=i, load_1min=load, seconds=row["seconds"],
                              shared_seconds=step["seconds"], dex_seconds=row["_seconds"][":app:shared dex"],
                              apk_seconds=row["_seconds"][APP + " apk"], peak_rss_kib=row["peak_rss_kib"],
                              sha256=row["sha256"], **evidence(out))
                samples.append(sample)
                results.append(row)
            require_same_apk(*results)
            if results[0]["sha256"] in seen:
                raise ValueError(f"Repeated APK on a fresh edit {i}")
            seen.add(results[0]["sha256"])
            for key in ("classes", "lookups"):
                if samples[-1][key] != samples[-2][key]:
                    raise ValueError(f"Different shared {key} at edit {i}")

    # Both warm servers are gone. Build the final revision with the candidate
    # in a third, empty output tree. Keep this outside the timed sample set.
    out = root.parent / "out2"
    with ExitStack() as stack:
        clean = measure(root, start(stack, binaries[1], out), "clean final edit", variant="debug", targets=(APP,))
        require_same_apk(results[-1], clean)
        comparison = evidence(out)
        for key, digest in comparison.items():
            if digest != samples[-1][key]:
                raise ValueError(f"Different shared {key} in clean build")
    return samples, dict(edit=rounds, sha256=clean["sha256"], **comparison)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--rounds", type=int, choices=range(2, 21, 2), default=6)
    parser.add_argument("--threads", type=int, default=2, help="Tandoor thread budget for both binaries")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    bins = [p.resolve(strict=True) for p in (args.before, args.after)]
    if any(p.name != "tandoor" or not os.access(p, os.X_OK) for p in bins):
        parser.error("Use two executable binaries named tandoor in separate directories")
    if args.threads < 1:
        parser.error("--threads must be positive")
    os.environ.update(TANDOOR_CACHE="off", TANDOOR_THREADS=str(args.threads))
    for name in ("TANDOOR_OUT", "CI", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve() / "app"
        migrate(args.source, root)
        java = str(Path(os.environ["JAVA_HOME"]) / "bin/java") if os.getenv("JAVA_HOME") else "java"
        version = subprocess.check_output([java, "-version"], stderr=subprocess.STDOUT, text=True)
        samples, clean = run(root, bins, args.rounds)
        report = dict(revision=REVISION, platform=platform.platform(), threads=args.threads,
                      java=version.splitlines()[0], heap_override=os.getenv("TANDOOR_HEAP"),
                      before=sha256(bins[0]), after=sha256(bins[1]), samples=samples, clean=clean)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    for label in ("before", "after"):
        rows = [s for s in report["samples"] if s["binary"] == label and s["edit"]]
        print(label, f"median of {len(rows)} fresh edits",
              f"{median(s['seconds'] for s in rows):.3f}s total",
              f"{median(s['shared_seconds'] for s in rows):.3f}s shared Kotlin",
              f"{median(s['dex_seconds'] for s in rows):.3f}s shared DEX",
              f"{median(s['apk_seconds'] for s in rows):.3f}s APK")
