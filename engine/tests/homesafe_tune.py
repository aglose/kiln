"""Compare thread, heap and JIT settings for clean HomeSafe builds on one hosted runner.

Every setting builds the same published revision offline from an empty output
tree, in an order that each shard rotates. All APKs must have the same bytes.
Only settings, step kinds, durations and hashes leave the runner.
"""
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
from statistics import median

import homesafe_benchmark as driver
from homesafe import run
from homesafe_bench import invoke, order

SETTINGS = {
    "2 threads, 3g": dict(TANDOOR_THREADS="2", TANDOOR_HEAP="3g"),
    "4 threads, 3g": dict(TANDOOR_THREADS="4", TANDOOR_HEAP="3g"),
    "4 threads, 6g": dict(TANDOOR_THREADS="4", TANDOOR_HEAP="6g"),
    # Overrides the C1-only default of a one-build process: the last flag counts.
    "4 threads, 6g, C2": dict(TANDOOR_THREADS="4", TANDOOR_HEAP="6g",
                              TANDOOR_JAVA_OPTIONS="-XX:TieredStopAtLevel=4"),
}


def rotate(names, shard):
    names = list(names)
    return names[shard % len(names):] + names[:shard % len(names)]


def available():
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith("MemAvailable:"):
            return int(line.split()[1]) // 1024


def timed(root, env, command, stage):
    """The least memory that was left also covers R8, aapt2 and other processes."""
    low, done = [available()], Event()

    def sample():
        while not done.wait(0.5):
            low[0] = min(low[0], available())
    watch = Thread(target=sample, daemon=True)
    watch.start()
    try:
        output, stats = invoke(root, env, command, stage)
    finally:
        done.set()
        watch.join()
    return output, stats, low[0]


def kinds(report):
    totals = Counter()
    for row in report["steps"]:
        totals[row["step"].partition(" ")[2].split(" ")[0]] += row["seconds"]
    return {k: round(v, 1) for k, v in totals.most_common(12)}


def pairs(shard):
    return [name for i in range(3) for name in order(["baseline", "harness"], shard + i)]


def paired_changes(rows):
    """Compare adjacent runs, even when a pair starts with the new engine."""
    if len(rows) != 6:
        raise ValueError
    changes = []
    for i in range(0, len(rows), 2):
        pair = {r["setting"]: r for r in rows[i:i+2]}
        old, new = pair["baseline"], pair["harness"]
        changes.append(dict(wall_pct=round(100 * (new["seconds"] / old["seconds"] - 1), 1),
                            shrink_pct=round(100 * (new["steps"]["shrink"] / old["steps"]["shrink"] - 1), 1)))
    return changes


def measure(variant, shard, work, r8):
    source = Path("source").resolve()
    env = driver.environment(work, {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME",
                                                              "TANDOOR_CMDLINE_TOOLS")})
    env.update(TANDOOR_STORE=os.environ["TANDOOR_STORE"], TANDOOR_CACHE="off", TANDOOR_STRICT_IMPORT="1")
    archive, root = work / "source.tar", work / "app"
    run(source, env, ["git", "archive", "-o", archive, "HEAD"], "archive")
    binaries = Path(os.environ["RUNNER_TEMP"])
    args = ["build", ":androidApp", "--variant", variant, "--once", "--locked", "--json"]
    rows, reference = [], None
    settings = pairs(shard) if r8 else rotate(SETTINGS, shard)
    for name in ["prepare", *settings]:
        shutil.rmtree(root, ignore_errors=True)
        root.mkdir()
        run(root, env, ["tar", "-xf", archive], "unpack")
        if variant == driver.VARIANT:
            driver.prepare_locked(root)
        print("Building", name, flush=True)
        offline = [] if name == "prepare" else ["--offline"]
        options = SETTINGS["4 threads, 6g"] if r8 else SETTINGS.get(name, SETTINGS["2 threads, 3g"])
        binary = binaries / ("baseline" if name == "baseline" else "harness")
        output, stats, low = timed(root, dict(env, **options), [binary, *args, *offline], name)
        report = json.loads(output)
        apk = root / f".tandoor/{variant}/androidApp/androidApp-{variant}.apk"
        if report.get("ok") is not True or report.get("signed") is not True or root / report["apk"] != apk:
            raise ValueError
        digest = sha256(apk.read_bytes()).hexdigest()
        reference = reference or digest
        if digest != reference:
            raise ValueError("APK bytes differ between settings")
        steps = kinds(report)
        if r8 and not steps.get("shrink"):
            raise ValueError
        rows.append(dict(setting=name, **stats, least_available_mib=low, steps=steps))
        print(name, stats["seconds"], "s", steps.get("shrink"), "s shrink",
              stats["peak_kib"], "KiB peak", low, "MiB left", flush=True)
    return rows, reference


def main(variant, shard, r8=False):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or variant not in ("debug", driver.VARIANT):
        raise ValueError
    with TemporaryDirectory() as temp:
        rows, digest = measure(variant, shard, Path(temp).resolve(), r8)
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd="source", text=True).strip()
    metrics = dict(source=head, variant=variant, shard=shard, samples=rows,
                   apk_sha256=digest, cpu_count=os.cpu_count(), harness=os.environ["GITHUB_SHA"])
    if r8:
        metrics["baseline"] = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd="baseline", text=True).strip()
        metrics["pairs"] = paired_changes(rows[1:])
    Path("metrics.json").write_text(json.dumps(metrics, indent=2))
    first = "baseline" if r8 else next(iter(SETTINGS))
    base = median(r["seconds"] for r in rows if r["setting"] == first)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(f"## Clean {variant}, shard {shard}, identical APKs", file=out)
        if r8:
            wall = median(p["wall_pct"] for p in metrics["pairs"])
            shrink = median(p["shrink_pct"] for p in metrics["pairs"])
            print(f"Median paired change in wall time {wall:+.1f}%, shrink time {shrink:+.1f}%.", file=out)
        print("\n|Setting|Seconds|vs baseline median|Shrink s|Peak RSS MiB|MiB left|\n"
              "|---|---:|---:|---:|---:|---:|", file=out)
        for row in rows[1:]:
            print(f"|{row['setting']}|{row['seconds']}|{100 * (row['seconds'] / base - 1):+.1f}%|"
                  f"{row['steps'].get('shrink', '')}|{row['peak_kib']/1024:.0f}|{row['least_available_mib']}|", file=out)


if __name__ == "__main__":
    try:
        main(sys.argv[1], int(sys.argv[2]), sys.argv[3:] == ["r8"])
    except Exception as error:
        # Blocked holds a fixed stage name and exit code, never tool output.
        sys.exit(f"Tuning failed: {type(error).__name__}: {error if type(error).__name__ == 'Blocked' else ''}")
