"""Whole clean builds: Gradle, Tandoor as it is today and Tandoor with the program, in changing order on one runner."""
import hashlib, json, os, sys, subprocess, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import clean_race as race
sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
import native_program

PROGRAM = os.environ["PROGRAM"]
usual = race.environment
setting = {"native": "off"}
# As a machine with 2 processors and 8 GB: every process of the build may use two of them, and Tandoor gets the heap that it would choose there.
SMALL = ["taskset", "-c", "0,1"] if os.environ.get("SMALL") else []
race.environment = lambda tool: dict(usual(tool), **({"TANDOOR_NATIVE": setting["native"], **({"TANDOOR_HEAP": "3g"} if SMALL else {})} if tool == "tandoor" else {}))


def hashes(report):
    # Compare outside of timing. Keep private file names, warnings and their bytes on this runner.
    out = race.APP / ".tandoor"
    paths = [out, *(race.STORE / n for n in ("dex", "synthetics", "desugaring", "desugared"))]
    skip = {"state.json", "worker.log", "worker.pid", "program.log", "program.pid", "apk-state", "ic", "why.json", "native-counts"}
    files = {}
    for root in paths:
        for f in root.rglob("*"):
            if f.is_file() and not skip.intersection(f.relative_to(root).parts):
                files[str(f.relative_to(race.RACE))] = native_program.sha256(f)
    files["warnings"] = hashlib.sha256(json.dumps(report.get("warnings"), sort_keys=True).encode()).hexdigest()
    if not files.get(str(Path(report["apk"]).resolve().relative_to(race.RACE)) if Path(report["apk"]).is_absolute() else str((race.APP / report["apk"]).relative_to(race.RACE))):
        raise race.Failed("APK missing")
    return files


def main():
    app, case, *_ = race.config()
    rounds, rows, made_first = int(os.environ.get("ROUNDS", "3")), [], {}
    names = os.environ["SETTINGS"].split(",")
    flip = int(os.environ.get("RUNNER_INDEX", "1")) % 2
    build("off", offline=False)
    race.fresh("tandoor")
    race.forget_derived()
    env = dict(race.environment("tandoor"), GRAALVM_HOME=os.environ["GRAALVM_HOME"],
               TANDOOR=str(Path(os.environ["RUNNER_TEMP"]) / "engine/tandoor"), VARIANT=race.config()[3])
    before = time.monotonic()
    # HomeSafe is private. Only forward fixed diagnostics and timings.
    result = subprocess.run([sys.executable, "-Bu", native_program.__file__, "make", race.APP, PROGRAM, race.MODULE[app]],
                            capture_output=True, env=env, timeout=4800)
    for line in result.stdout.decode(errors="replace").splitlines():
        if line.startswith("PROBE "):
            print(line)
    if result.returncode:
        sys.exit("could not train strictly")
    print("Built in", round(time.monotonic() - before, 1))
    race.stop_all()
    build("gradle", offline=False)
    for i in range(rounds):
        for name in names[:: 1 if (i + flip) % 2 else -1]:
            output, stats = build(name)
            made = race.keep("gradle" if name == "gradle" else "tandoor", output)
            row = dict(app=app, case=case, round=i + 1, setting=name, seconds=stats["seconds"], cpu=stats["cpu_seconds"], used_mib=stats["used_mib"], result=made["result"])
            if name != "gradle":
                report = json.loads(output)
                files = hashes(report)
                first = made_first.setdefault("first", files)
                diff = [p for p in files.keys() | first.keys() if files.get(p) != first.get(p)]
                row.update(files=len(files), differences=len(diff), same=not diff,
                           resource_logs=sum(p.endswith("/r8/resources.txt") for p in diff),
                           r8_metadata=sum(p.endswith("/r8/r8.json") for p in files),
                           metadata_changes=sum(p.endswith("/r8/r8.json") for p in diff),
                           mapping_changed=any(p.endswith("/mapping.txt") for p in diff),
                           dex_changed=sum(p.endswith(".dex") for p in diff),
                           report_changes=sum("/r8/" in p for p in diff),
                           warnings_changed="warnings" in diff,
                           apk_changed=any(p.endswith(".apk") for p in diff))
                events = [line for f in (race.APP / ".tandoor").rglob("native-counts") for line in f.read_text().splitlines()]
                row.update(native=bool(events), shrink=events.count("shrink"), fallback=events.count("failed"))
                if name == "program" and (row["fallback"] or (case == "optimized" and not (row["shrink"] and row["r8_metadata"]))):
                    row["same"] = False
            rows.append(row)
            print(json.dumps(row), flush=True)
            Path("pairs.json").write_text(json.dumps(rows, indent=1))
            if row.get("fallback") or (name == "program" and not row["shrink"]):
                sys.exit("native shrink did not complete")
    if not all(r.get("same", True) for r in rows) or not all(r["native"] == (r["setting"] == "program") for r in rows if "native" in r):
        sys.exit("outputs differ, or the program was not used")


def build(name, offline=True):
    tool = "gradle" if name == "gradle" else "tandoor"
    setting["native"] = PROGRAM if name == "program" else "off"
    race.fresh(tool)
    race.forget_derived()
    race.settle()
    output, stats = race.measured(race.APP, race.environment(tool), [*SMALL, *race.command(tool, offline, engine="tandoor")], name)
    race.stop_all()
    return output, stats


race.prepare()
main()
