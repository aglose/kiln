"""Hosted before/after pairs of clean and incrementally optimized HomeSafe APKs."""
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import sys
from tempfile import TemporaryDirectory

from homesafe import run
from homesafe_benchmark import environment, prepare_locked, VARIANT
from homesafe_bench import apk, add_probe, build_commands, REVISION
from homesafe_tune import kinds, paired_changes, pairs, timed


def outputs(root, output):
    path = apk(root, "tandoor", output, VARIANT)
    # APK covers the signed DEX, packaged resources and embedded profiles.
    # Check the final R8 + Compose map and install profiles separately.
    files = {"apk": path, "mapping": path.parent / "mapping.txt"}
    for api in ("28", "31"):
        files["dm" + api] = path.parent / "profile" / api / path.with_suffix(".dm").name
    return {label: sha256(file.read_bytes()).hexdigest() for label, file in files.items()}


def measure(work, shard):
    source = Path("source").resolve()
    binaries = Path(os.environ["RUNNER_TEMP"])
    env = environment(work, {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME", "TANDOOR_CMDLINE_TOOLS")})
    env.update(TANDOOR_THREADS="4", TANDOOR_HEAP="6g")
    if run(source, env, ["git", "rev-parse", "HEAD"], "revision").decode().strip() != REVISION:
        raise ValueError
    archive, root = work / "source.tar", work / "app"
    run(source, env, ["git", "archive", "-o", archive, REVISION], "archive")
    args = build_commands(binaries, VARIANT)["tandoor"][1:]

    def fresh():
        if root.exists():
            shutil.rmtree(root)
        root.mkdir()
        run(root, env, ["tar", "-xf", archive], "unpack")
        prepare_locked(root)

    # The unmeasured build doubles as the clean reference for the edit.
    fresh()
    add_probe(root, VARIANT)
    prep = run(root, env, [binaries / "baseline", *(a for a in args if a != "--offline")], "prepare")
    reference = {"edit": outputs(root, prep)}
    samples = {"cold": [], "edit": []}
    for i, name in enumerate(pairs(shard)):
        fresh()
        lock = (root / "tandoor.lock").read_bytes()
        for phase in samples:
            if phase == "edit":
                add_probe(root, VARIANT)
            print("Building", i // 2 + 1, name, phase, flush=True)
            output, stats, low = timed(root, env, [binaries / name, *args], phase)
            if (root / "tandoor.lock").read_bytes() != lock:
                raise ValueError
            hashes = outputs(root, output)
            if hashes != reference.setdefault(phase, hashes) or reference["cold"]["apk"] == reference["edit"]["apk"]:
                raise ValueError
            steps = kinds(json.loads(output))
            if not steps.get("shrink"):
                raise ValueError
            samples[phase].append(dict(setting=name, pair=i // 2 + 1, steps=steps, least_available_mib=low, **stats))
            print(stats["seconds"], "s,", steps["shrink"], "s shrink,", low, "MiB left", flush=True)
    fresh()
    add_probe(root, VARIANT)
    rebuilt = run(root, env, [binaries / "harness", *args], "verify")
    if outputs(root, rebuilt) != reference["edit"]:
        raise ValueError
    return samples, reference


def main(shard):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise ValueError
    with TemporaryDirectory() as tmp:
        samples, reference = measure(Path(tmp).resolve(), shard)
    base = run(Path("baseline"), os.environ, ["git", "rev-parse", "HEAD"], "baseline").decode().strip()
    changes = {phase: paired_changes(rows) for phase, rows in samples.items()}
    metrics = dict(source=REVISION, harness=os.environ["GITHUB_SHA"], baseline=base, shard=shard,
                   cpu_count=os.cpu_count(), samples=samples, changes=changes, sha256=reference)
    Path("metrics.json").write_text(json.dumps(metrics, indent=2))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(f"## Optimized builds, runner {shard}, identical outputs by phase\n", file=out)
        print("|Phase|Pair|Wall change|Shrink change|\n|---|---:|---:|---:|", file=out)
        for phase, rows in changes.items():
            for i, row in enumerate(rows, 1):
                print(f"|{phase}|{i}|{row['wall_pct']:+.1f}%|{row['shrink_pct']:+.1f}%|", file=out)


if __name__ == "__main__":
    try:
        main(int(sys.argv[1]))
    except Exception as error:
        # Never print tool output, paths or input values.
        sys.exit(f"Optimized edit comparison failed ({type(error).__name__})")
