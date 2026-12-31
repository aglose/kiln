"""Whole clean builds: Gradle, Tandoor as it is today and Tandoor with the program, in changing order on one runner."""
import hashlib, json, os, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import clean_race as race

PROGRAM = os.environ["PROGRAM"]
usual = race.environment
setting = {"native": "off"}
# As a machine with 2 processors and 8 GB: every process of the build may use two of them, and Tandoor gets the heap that it would choose there.
SMALL = ["taskset", "-c", "0,1"] if os.environ.get("SMALL") else []
race.environment = lambda tool: dict(usual(tool), **({"TANDOOR_NATIVE": setting["native"], **({"TANDOOR_HEAP": "3g"} if SMALL else {})} if tool == "tandoor" else {}))


def reports():
    return {str(f.relative_to(race.OUT / "tandoor")): hashlib.sha256(f.read_bytes()).hexdigest()[:12] for f in sorted((race.OUT / "tandoor").rglob("*.txt"))}


def main():
    app, case, *_ = race.config()
    rounds, rows, made_first = int(os.environ.get("ROUNDS", "3")), [], {}
    names = os.environ["SETTINGS"].split(",")
    flip = int(os.environ.get("RUNNER_INDEX", "1")) % 2
    for name in ("gradle", "off"):     # fills the downloads of both tools, and is not counted
        if name in names:
            build(name, offline=False)
    for i in range(rounds):
        for name in names[:: 1 if (i + flip) % 2 else -1]:
            output, stats = build(name)
            made = race.keep("gradle" if name == "gradle" else "tandoor", output)
            row = dict(app=app, case=case, round=i + 1, setting=name, seconds=stats["seconds"], cpu=stats["cpu_seconds"], used_mib=stats["used_mib"], result=made["result"])
            if name != "gradle":
                report = json.loads(output)
                row["reports"] = reports()
                row["native"] = (race.APP / ".tandoor").is_dir() and any((race.APP / ".tandoor").rglob("program.log"))
                row["notes"] = sum("faster program" in w["message"] for w in report.get("warnings") or ())
                row["steps"] = sorted(([s["step"], round(s["start"], 1), round(s["seconds"], 1)] for s in report.get("steps", ())), key=lambda s: -s[2])[:8]
                same = made_first.setdefault("first", (row["result"], row["reports"]))
                row["same"] = same == (row["result"], row["reports"])
            rows.append(row)
            print(json.dumps(row), flush=True)
            Path("pairs.json").write_text(json.dumps(rows, indent=1))
    if not all(r.get("same", True) for r in rows) or not all(r["native"] == (r["setting"] == "program") for r in rows if "native" in r):
        sys.exit("outputs differ, or the program was not used")


def build(name, offline=True):
    tool = "gradle" if name == "gradle" else "tandoor"
    setting["native"] = PROGRAM if name == "program" else "off"
    race.fresh(tool)
    race.forget_derived()
    race.settle()
    output, stats = race.measured(race.APP, race.environment(tool), [*SMALL, *race.command(tool, offline, engine="later" if name == "later" else "tandoor")], name)
    race.stop_all()
    return output, stats


race.prepare()
main()
