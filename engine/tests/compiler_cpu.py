"""Compare full cold builds against controls. Record host and compiler CPU and require output parity."""
from hashlib import sha256
import json
import os
from pathlib import Path
import sys
from threading import Event, Thread

import clean_race as race


def digest(files, root):
    rows = [(str(f.relative_to(root)), sha256(f.read_bytes()).hexdigest()) for f in sorted(files)]
    return len(rows), sha256(repr(rows).encode()).hexdigest()


def outputs(output):
    data = json.loads(output)
    root = race.APP / ".tandoor"
    files = [f for f in root.rglob("*") if f.is_file()]
    stability = race.RACE / "stability"
    results = dict(apk=sha256((race.APP / data["apk"]).read_bytes()).hexdigest(),
                   classes=digest([f for f in files if f.suffix == ".class"], root),
                   lookups=digest([f for f in files if f.name=="names"], root),
                   metadata=digest([f for f in files if f.suffix in (".kotlin_module", ".kotlin_builtins")], root),
                   dex=digest([f for f in files if f.suffix == ".dex"], root),
                   warnings=(len(data["warnings"]), sha256(json.dumps(data["warnings"], sort_keys=True).encode()).hexdigest()),
                   reports=digest([f for f in stability.rglob("*") if f.is_file()], stability))
    if not results["classes"][0] or not results["metadata"][0] or (os.environ["CASE"] == "stability" and not results["reports"][0]):
        raise race.Failed("missing compiler output")
    return results


def samples(done, threads):
    tick = os.sysconf("SC_CLK_TCK")
    while not done.wait(0.4):
        try:
            pid = int((race.APP / ".tandoor/debug/worker.pid").read_text())
            folders = (Path("/proc") / str(pid) / "task").glob("[0-9]*")
            for folder in folders:
                cmd, _, raw = (folder / "stat").read_text().rpartition(") ")
                name = cmd.partition("(")[2]
                kind = next((k for k in ("C1", "C2", "GC Thread", "VM Thread") if name.startswith(k)), "other")
                threads[folder.name] = kind, sum(map(int, raw.split()[11:13])) / tick
        except (OSError, ValueError):
            pass


def main():
    race.prepare()
    race.fresh("tandoor")
    race.build("tandoor", False)
    race.stop_all()
    seen = None
    normal = race.environment
    rows = []
    for trial, opts in [
        ("main",""), ("split-2","-Dtest.shards=2"), ("split-3","-Dtest.shards=3"),
        ("two backend threads","-Dtest.parallel=true"), ("fold paths",""), ("main",""),
        *(("C1 "+str(n), "-XX:C1MaxInlineSize="+str(n)) for n in [15, 8, 20, 4, 12, 15]),
        ("main","")]:
        race.environment = lambda tool: dict(normal(tool), TANDOOR_JAVA_OPTIONS=opts, **({"TEST_LITERAL":"1"} if trial=="fold paths" else {}))
        print(trial,flush=True)
        done, threads = Event(), {}
        observer = Thread(target=samples, args=(done,threads), daemon=True)
        observer.start()
        try:
            output, stats = race.clean("tandoor")
        except race.Failed:
            print("build failed",trial,flush=True)
            if trial=="main":
                raise
            rows.append(dict(trial=trial,diff=["build failed"]))
            continue
        finally:
            done.set()
            observer.join()
            race.stop_all()
        result = outputs(output)
        seen = seen or result
        diff = [k for k in result if result[k]!=seen[k]]
        cpu = {k: round(sum(t for name,t in threads.values() if name==k),2) for k in {v[0] for v in threads.values()}}
        steps = json.loads(output)["steps"]
        totals = {kind: round(sum(s["seconds"] for s in steps if race.kind_of(s['step'])==kind),2) for kind in ("Kotlin","D8")}
        resources = [s['seconds'] for s in steps if s['step']==':resources kotlin']
        probe = [p.read_text() for p in (race.APP/".tandoor").rglob("probe")
                 if p.is_file() and p.read_text().replace("/","").isdigit()]
        row = dict(trial=trial,probe=probe,cpu=cpu,totals=totals,resources=resources,diff=diff,**stats)
        rows.append(row)
        print(row,flush=True)
        Path("metrics.json").write_text(json.dumps(dict(cpu=race.cpu_model(),samples=rows),indent=1))
    if not all(r.get("probe") for r in rows) or any(r["diff"] for r in rows):
        raise race.Failed("outputs differ")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        tb = error.__traceback__
        while tb.tb_next:
            tb = tb.tb_next
        sys.exit(f"{type(error).__name__} {error if isinstance(error, race.Failed) else ''} ({Path(tb.tb_frame.f_code.co_filename).name}:{tb.tb_lineno})")
