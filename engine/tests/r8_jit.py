"""Compare one-shot R8 workers of two engines in the hosted clean race fixture.

Use the source, SDK and environment of engine-clean-race.yml, with the old and new
engines in RUNNER_TEMP/engine/{baseline,tandoor}. No product or warning leaves the job.
"""
from hashlib import sha256
import json
import os
from pathlib import Path
from threading import Event, Thread

import clean_race as race
import homesafe_defaults as limits


def outputs(report):
    """Compare signed bytes, all shrink outputs, install profiles and diagnostics."""
    if report["ok"] is not True or report["signed"] is not True:
        raise ValueError("expected a signed build")
    product = race.APP / (report.get("bundle") or report["apk"])
    folder = product.parent
    files = [product, folder / "mapping.txt", folder / "r8/r8.json", folder / "r8/mapping.txt"]
    for name in ("r8", "profile"):
        files.extend(p for p in (folder / name).rglob("*") if p.is_file())
    return {p.relative_to(folder): sha256(p.read_bytes()).digest() for p in files}, report["warnings"]


def check(engine, offline=True, small=False):
    _, _, _, variant, _ = race.config()
    race.fresh("tandoor")
    race.forget_derived()
    race.settle()
    command = race.command("tandoor", offline=offline, engine=engine)
    env = race.environment("tandoor")
    events = race.RACE / "events"
    if small:
        limits.SCOPE = ["MemoryMax=8G", "MemorySwapMax=0", "CPUQuota=200%"]
        command = limits.scoped(command, env, events)
    # Record only the flags under test. The worker for R8 lives for one step.
    seen, done = set(), Event()

    def sample():
        while not done.wait(0.25):
            try:
                pid = int((race.APP / ".tandoor" / variant / "worker.pid").read_text())
                args = (Path("/proc") / str(pid) / "cmdline").read_bytes().split(b"\0")
            except (OSError, ValueError):
                continue
            if b"-XX:FreqInlineSize=100" in args:
                seen.add(sum(a.startswith(b"-XX:Tier4") for a in args))

    monitor = Thread(target=sample, daemon=True)
    monitor.start()
    try:
        output, stats = race.measured(race.APP, env, command, engine)
    finally:
        done.set()
        monitor.join()
        race.stop_all()
    report = json.loads(output)
    settings = report["settings"]
    shrink, = (s["seconds"] for s in report["steps"] if s["step"].endswith(" shrink"))
    print(engine, settings, stats, "shrink", shrink, "tier 4 flags", sorted(seen))
    if small:
        if limits.killed(events.read_text()) or settings["cpus"] != 2 or settings["memoryMiB"] != 8192:
            raise ValueError("expected a two-CPU 8 GiB build without OOM kills")
    if seen != ({4} if engine == "tandoor" and not small else {0}):
        raise ValueError("unexpected R8 JVM policy")
    return outputs(report)


def compare(reference, control, candidate):
    # Compare everything, including the resource shrinker's debug log. Report
    # separately when that file varies even between clean runs of the old engine.
    debug = Path("r8/resources.txt")
    def differences(a, b):
        return {p for p in a.keys() | b.keys() if a.get(p) != b.get(p)}
    old, new = differences(reference[0], control[0]), differences(control[0], candidate[0])
    for label, changes in (("baseline repeats", old), ("candidate vs baseline", new)):
        print(label, "resource debug log changed", debug in changes,
              "other files changed", len(changes - {debug}))
    if reference[1] != control[1] or control[1] != candidate[1]:
        raise ValueError("warnings differ")
    if (old | new) - {debug}:
        raise ValueError("signed product, R8 output or profile differs")
    if debug in old | new:
        if debug not in old or not all(debug in item[0] for item in (reference, control, candidate)):
            raise ValueError("resource debug log missing or changed only with candidate")
    print("Compared", len(reference[0]), "files and", len(reference[1]), "warnings")


def main():
    race.prepare()
    app, case, *_ = race.config()
    reference = check("baseline", offline=False)
    names = ("baseline", "tandoor") if case == "optimized" else ("tandoor", "baseline")
    pair = {name: check(name) for name in names}
    compare(reference, pair["baseline"], pair["tandoor"])
    if app == race.KOTLINCONF and case == "optimized":
        compare(reference, pair["baseline"], check("tandoor", small=True))
        print("Small runner matched")


if __name__ == "__main__":
    try:
        main()
    finally:
        if os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted":
            race.wipe(race.RACE)
