"""Whole clean builds of one engine with other settings for its compiler JVM, in mirrored order on one hosted runner.

SETTINGS names the settings, with ; between them. The first is what the others are compared with. ROUNDS says how often the whole list runs.
Only fixed labels, numbers, hashes and names of steps leave the runner.
"""
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import clean_race as race

T4 = lambda n: f"-XX:Tier4InvocationThreshold={5000 * n} -XX:Tier4MinInvocationThreshold={600 * n} -XX:Tier4CompileThreshold={15000 * n} -XX:Tier4BackEdgeThreshold={40000 * n}"
C1 = "-XX:TieredStopAtLevel=1"
JVM = {
    "today": None,
    "one C1": C1,
    "one C2": "",
    "one C2 later4": T4(4),
    "one C2 later8": T4(8),
    "one C2 later16": T4(16),
    "one C2 later32": T4(32),
    "one C2 later8 delay0": T4(8) + " -XX:Tier3DelayOn=0",
    "one C2 inline20": "-XX:FreqInlineSize=20",
    "one C2 thread1": "-XX:CICompilerCount=2",
    "one C2 later4 thread1": T4(4) + " -XX:CICompilerCount=2",
}
JVM["warm"] = ""      # a snapshot made by warm.py
EXTRA = {}
usual, current = race.environment, {"name": "today"}


def environment(tool):
    env, options = usual(tool), JVM[current["name"]]
    if tool == "tandoor":
        env.update(EXTRA)
    if tool == "tandoor" and current["name"] == "warm":
        env.update(TANDOOR_TRIAL="shared", WARM_IMAGE=os.environ["WARM_IMAGE"])
    elif tool == "tandoor" and options is not None:
        env.update(TANDOOR_TRIAL="shared", TANDOOR_JAVA_OPTIONS=options)
    return env


race.environment = environment


def digest(paths, root):
    rows = [(str(f.relative_to(root)), sha256(f.read_bytes()).hexdigest()) for f in sorted(paths)]
    return dict(files=len(rows), sum=sha256(repr(rows).encode()).hexdigest()[:16])


def outputs(output):
    """Classes, metadata, dex, the APK or the reports, and all warnings."""
    report, root = json.loads(output), race.APP
    found = dict(classes=digest([f for f in (root / ".tandoor").rglob("*") if f.is_file() and f.suffix in (".class", ".kotlin_module", ".dex", ".kotlin_builtins")], root),
                 warnings=sha256(json.dumps(report.get("warnings"), sort_keys=True).encode()).hexdigest()[:16], warned=len(report.get("warnings") or ()))
    for kind in ("apk", "bundle"):
        if report.get(kind):
            found[kind] = sha256((root / report[kind]).read_bytes()).hexdigest()[:16]
    if report.get("reports"):
        found["reports"] = digest([root / f for r in report["reports"] for f in r["files"]], root)
    if (race.RACE / "stability").is_dir():
        found["stability"] = digest([f for f in (race.RACE / "stability").rglob("*") if f.is_file()], race.RACE)
    return found


def main(prepare=race.prepare):
    prepare()
    app, case, *_ = race.config()
    names = [n for n in os.environ["SETTINGS"].split(";") if n]
    flip, first, rows = int(os.environ["RUNNER_INDEX"]) % 2, None, []
    race.fresh("tandoor")
    race.build("tandoor", False)          # fills the downloads, not counted
    race.stop_all()
    for i in range(int(os.environ["ROUNDS"])):
        for name in names[:: -1 if (i + flip) % 2 else 1]:
            current["name"] = name
            output, stats = race.clean("tandoor")
            race.stop_all()
            made = outputs(output)
            first = first or made
            steps = json.loads(output).get("steps", ())
            sums = Counter()
            for s in steps:
                sums[race.kind_of(s["step"])] += s["seconds"]
            rows.append(dict(app=app, case=case, round=i + 1, setting=name, **stats, same=made == first, sums={k: round(v, 1) for k, v in sums.most_common(6)},
                             slowest=sorted(([s["step"], round(s["start"], 1), round(s["seconds"], 1)] for s in steps), key=lambda s: -s[2])[:6]))
            print(json.dumps(rows[-1]), flush=True)
            if made != first:
                print("DIFFERENT", {k: (first.get(k), v) for k, v in made.items() if first.get(k) != v}, flush=True)
            Path("pairs.json").write_text(json.dumps(rows, indent=1))
    if not all(r["same"] for r in rows):
        sys.exit("outputs differ")


if __name__ == "__main__":
    try:
        main()
    except race.Failed as error:
        sys.exit(f"failed: {error}")
