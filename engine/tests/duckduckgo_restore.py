"""Time dependency restores separately from the fresh jobs that populated them.

All turns use the pinned engine, inputs, key and checkout location from the
network run. Actions saves and restores only the explicit dependency folders.
No keystore, project directory, build cache, or Tandoor actions are exported.
"""
import json
import os
from pathlib import Path
import shutil
import sys

from clean_race import LIBRARIES
from duckduckgo_fresh import benchmark, begin, ci, cold, sample, settle

# Like the Tandoor store, keep downloads and derivatives of dependencies.
# Include Gradle's wrapper and generated API JARs. Do not export init scripts,
# local configuration, per-project state, daemons or compiled task outputs.
GRADLE = ("wrapper/dists", "caches/modules-2", "caches/jars-*", "caches/transforms-*",
          "caches/*/transforms", "caches/*/generated-gradle-jars", "caches/*/kotlin-dsl",
          "caches/*/groovy-dsl")
ORDER = [(pair, tool) for pair, tools in enumerate(cold.PAIRS, 1) for tool in tools]


def seed(root, tool):
    settle()
    gradle = tool == "gradle"
    state = root / tool
    source = state / ("gradle" if gradle else "store")
    target = root / "cache" / tool
    target.mkdir(parents=True)
    for pattern in GRADLE if gradle else LIBRARIES:
        for path in source.glob(pattern):
            dest = target / path.relative_to(source)
            dest.parent.mkdir(parents=True, exist_ok=True)
            path.rename(dest)
    print(tool, "dependency cache bytes", sum(p.stat().st_size for p in target.rglob("*")
                                              if p.is_file() and not p.is_symlink()), flush=True)


def run(root, report, action, token):
    if action == "network":
        root.mkdir()
        network = report.with_name("ddg-fresh.json")
        benchmark(root, Path("upstream").resolve(), network, os.environ["FRESH_DUCKDUCKGO"], token, seed)
        previous = json.loads(network.read_text())
        result = {k: previous[k] for k in ("revision", "variant", "setting", "harness", "tandoor_commit",
                                           "tandoor_sha256", "image", "image_packages", "lock_sha256", "reference")}
        result.update(cache="dependency archives", runs=[], comparisons=[])
        report.write_text(json.dumps(result, indent=2) + "\n")
        return
    if action == "clear":
        # The next archive must arrive over the network even for the first turn.
        shutil.rmtree(root / "cache")
        return
    result = json.loads(report.read_text())
    runs = result["runs"]
    pair, tool = ORDER[len(runs)]
    if tool != os.environ["ARM"] or pair != int(os.environ["PAIR"]):
        raise ValueError("Unexpected pair order")
    template = root / ("original" if tool == "gradle" else "migrated")
    baseline = set(map(Path, result["image_packages"]))
    marker = root / "restore-start.json"
    if action == "begin":
        if marker.exists() or (root / "cache" / tool).exists():
            raise ValueError("Found previous restore state")
        start = begin(root, template, tool, baseline)
        marker.write_text(json.dumps([pair, tool, start]))
        return
    if action != "finish":
        raise ValueError(action)
    saved_pair, saved_tool, start = json.loads(marker.read_text())
    if (saved_pair, saved_tool) != (pair, tool):
        raise ValueError("Restore belongs to another turn")
    row, _ = sample(root, template, tool, pair, result["setting"], baseline, token, restore_start=start)
    runs.append(row)
    try:
        if tool == "tandoor":
            if ci.sha(template / "tandoor.lock") != result["lock_sha256"]:
                raise ValueError("Migrated lock changed")
            if row["sha256"] != result["reference"]["sha256"]:
                raise ValueError("Restored APK differs from the offline clean APK")
        if len(runs) % 2 == 0:
            if runs[-1]["identity"] != runs[-2]["identity"]:
                raise ValueError("APK identities differ")
            result["comparisons"].append(ci.compare("duckduckgo", root / "gradle.apk", root / "tandoor.apk"))
        if len(runs) == len(ORDER):
            cold.summarize(result, result["reference"], ("seconds", "build", "staged_seconds"))
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
                print("### DuckDuckGo playDebug · restored dependencies\n", file=out)
                print("Seconds include cache restore, SDK setup, verified engine deployment and build. "
                      "Both tools use actions/cache. Project outputs are excluded.\n", file=out)
                print("| Pair | Gradle | Tandoor | Target | Seconds over target |", file=out)
                print("|---|---:|---:|---:|---:|", file=out)
                for n in range(1, len(cold.PAIRS) + 1):
                    times = {r["tool"]: r["seconds"] for r in runs if r["pair"] == n}
                    g, t = times["gradle"], times["tandoor"]
                    print(f"| {n} | {g:.2f} | {t:.2f} | {g/4:.2f} | {t-g/4:+.2f} |", file=out)
    finally:
        report.write_text(json.dumps(result, indent=2) + "\n")
    marker.unlink()
    shutil.rmtree(root / tool)


if __name__ == "__main__":
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or not __debug__:
        raise SystemExit("Use a dedicated GitHub-hosted runner with Python assertions enabled")
    run(Path(os.environ["RUNNER_TEMP"]) / "ddg-race", Path("ddg-restored.json"),
        sys.argv[1], os.environ.pop("GH_TOKEN", None))
