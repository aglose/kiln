#!/usr/bin/env python3
"""Measure the KotlinConf APK server process tree and verify edits against a clean APK."""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory

from duckduckgo_profile import measure, require_same_apk, server, sha256
from kotlinconf_core import REVISION
from kotlinconf_edits import evidence
from kotlinconf_migrate import migrate
from kotlinconf_profile import APP, ASSET, MESSAGE, SOURCE, verify


def compare(baseline, report):
    """A timing comparison only makes sense for the same work and signing key."""
    if baseline["revision"] != report["revision"]:
        raise ValueError("KotlinConf revisions differ")
    def outputs(run):
        return [(row["label"], row["sha256"]) for row in run["samples"]]
    if outputs(baseline) != outputs(report):
        raise ValueError("Build sequence or signed APK hashes differ from the baseline")


def edit_summary(samples):
    """Only time fresh edits. Clean, unchanged and undo builds verify correctness."""
    edits = [row for row in samples if row["label"].startswith("edit ")]
    lines = [
        "### KotlinConf shared Kotlin edits",
        "",
        "| Edit | Total ms | Kotlin ms | DEX ms | APK ms | Peak RSS MiB |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    times = []
    for row in edits:
        timing = [1000 * value for value in (
            row["seconds"], row["compilers"][":app:shared kotlin"]["seconds"],
            row["dex_seconds"], row["apk_seconds"])]
        times.append(timing)
        cells = " | ".join(f"{ms:.0f}" for ms in timing)
        lines.append(f"| {row['label']} | {cells} | {row['peak_rss_kib'] / 1024:.1f} |")
    medians = " | ".join(f"{median(column):.0f}" for column in zip(*times))
    lines.append(f"| Median | {medians} | — |")
    return "\n".join(lines) + "\n\n"


def profile(root, rounds, check_reuse, clean_all):
    subprocess.run(["kiln", "lock", APP, "--variant", "debug", "--offline"], cwd=root, check=True)
    source = root / SOURCE
    original = source.read_bytes()
    asset = (root / ASSET).read_bytes()
    if original.count(MESSAGE) != 1:
        raise ValueError("Source marker changed")
    samples = []
    references = []

    def require_same_outputs(expected, actual):
        require_same_apk(expected, actual)
        for key in ("classes", "lookups"):
            if expected[key] != actual[key]:
                raise ValueError(f"Different shared {key} on {actual['label']}")

    def build(session, label, text=MESSAGE):
        load = os.getloadavg()[0]
        row = measure(root, session, label, variant="debug", targets=(APP,))
        if row["peak_rss_kib"] <= 0:
            raise ValueError(f"No server memory samples for {label}")
        if label != "unchanged" and ":app:shared kotlin" not in row["compilers"]:
            raise ValueError(f"Missing shared Kotlin step for {label}")
        out = Path(session[1]["KILN_OUT"])
        apk, = out.rglob("*.apk")
        verify(apk, text, asset)
        row.update(evidence(out))
        if label != "unchanged":
            row["dex_seconds"] = row["_seconds"][":app:shared dex"]
            row["apk_seconds"] = row["_seconds"][APP + " apk"]
        samples.append(dict(load_1min=load, **{k: v for k, v in row.items() if not k.startswith("_")}))
        return row

    with TemporaryDirectory(dir=root.parent) as out, server(root, out) as warm:
        baseline = build(warm, "initial")
        state = Path(out) / "debug/state.json"
        stamp = state.stat()
        noop = build(warm, "unchanged")
        require_same_outputs(baseline, noop)
        if noop["ran"]:
            raise ValueError("Unexpected work on an unchanged build")
        after = state.stat()
        if check_reuse and (stamp.st_ino, stamp.st_mtime_ns) != (after.st_ino, after.st_mtime_ns):
            raise ValueError("Unchanged build rewrote its saved state")
        for i in range(rounds):
            text = f"MapHandler missing {i:03d}".encode()
            source.write_bytes(original.replace(MESSAGE, text))
            edited = build(warm, f"edit {i + 1}", text)
            if edited["compilers"][":app:shared kotlin"]["restored"]:
                raise ValueError("Unexpected history hit on a new edit")
            if edited["sha256"] == baseline["sha256"]:
                raise ValueError("Stale APK after edit")
            if clean_all or i + 1 == rounds:
                references.append((edited, text))
            source.write_bytes(original)
            undo = build(warm, f"undo {i + 1}")
            require_same_outputs(baseline, undo)
            if check_reuse and not undo["compilers"][":app:shared kotlin"]["restored"]:
                raise ValueError("Expected the server to restore the shared Kotlin outputs on undo")
    for edited, text in references:
        source.write_bytes(original.replace(MESSAGE, text))
        label = "clean " + edited["label"] if clean_all else "clean final edit"
        with TemporaryDirectory(dir=root.parent) as out, server(root, out) as clean:
            require_same_outputs(edited, build(clean, label, text))
    return samples


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--rounds", type=int, choices=range(1, 11), default=4)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--summary", type=Path, help="append a Markdown table of fresh edits")
    parser.add_argument("--baseline", type=Path, help="compare with a profile using the same debug signing key")
    parser.add_argument("--check-reuse", action="store_true", help="require state reuse and warm undo restoration")
    parser.add_argument("--clean-all", action="store_true", help="repeat every edit in a new server and output tree")
    args = parser.parse_args(argv)
    os.environ.update(KILN_CACHE="off", KILN_THREADS="2")
    for name in ("KILN_OUT", "CI", "KILN_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    binary = shutil.which("kiln")
    if not binary:
        parser.error("Put the Kiln binary to measure on PATH")
    java = str(Path(os.environ["JAVA_HOME"]) / "bin/java") if os.getenv("JAVA_HOME") else "java"
    version = subprocess.check_output([java, "-version"], stderr=subprocess.STDOUT, text=True)
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve() / "app"
        migrate(args.source, root)
        report = dict(revision=REVISION, platform=platform.platform(), kiln_sha256=sha256(Path(binary)),
                      java=version.splitlines()[0], threads=2, heap_override=os.getenv("KILN_HEAP"),
                      samples=profile(root, args.rounds, args.check_reuse, args.clean_all))
    if args.baseline:
        compare(json.loads(args.baseline.read_text()), report)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    if args.summary:
        with args.summary.open("a", encoding="utf-8") as summary:
            summary.write(edit_summary(report["samples"]))


if __name__ == "__main__":
    main()
