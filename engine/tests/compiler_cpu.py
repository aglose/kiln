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


def t3(factor):
    return " ".join(f"-XX:Tier3{name}Threshold={int(factor*n)}" for name,n in
                    (("Invocation",200),("MinInvocation",100),("Compile",2000),("BackEdge",60000)))


def main():
    race.prepare()
    race.fresh("tandoor")
    race.build("tandoor", False)
    race.stop_all()
    seen = None
    normal = race.environment
    rows = []
    for trial, opts in [
        ("main", ""), ("later C1", t3(4)), ("earlier C1", t3(.25)),
        ("fewer profiles", "-XX:TypeProfileLevel=0"),
        ("shallow C2", "-XX:MaxInlineLevel=4"),
        ("lighter C1", "-XX:C1MaxInlineSize=15"),
        ("lighter profiling", "-XX:-C1ProfileInlinedCalls"),
        ("shorter C2 queue", "-XX:Tier4LoadFeedback=1"),
        ("longer C2 queue", "-XX:Tier4LoadFeedback=12"),
        ("main", "")]:
        if opts:
            import subprocess
            if subprocess.run(["java", *opts.split(), "-version"], capture_output=True).returncode:
                print("unsupported", trial)
                continue
        race.environment = lambda tool: dict(normal(tool), TANDOOR_JAVA_OPTIONS=opts)
        print(trial,flush=True)
        done, threads = Event(), {}
        observer = Thread(target=samples, args=(done,threads), daemon=True)
        observer.start()
        try:
            output, stats = race.clean("tandoor")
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
        row = dict(trial=trial,cpu=cpu,totals=totals,resources=resources,diff=diff,**stats)
        rows.append(row)
        print(row,flush=True)
        Path("metrics.json").write_text(json.dumps(dict(cpu=race.cpu_model(),samples=rows),indent=1))
    if any(r["diff"] for r in rows):
        raise race.Failed("outputs differ")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        tb = error.__traceback__
        while tb.tb_next:
            tb = tb.tb_next
        sys.exit(f"{type(error).__name__} {error if isinstance(error, race.Failed) else ''} ({Path(tb.tb_frame.f_code.co_filename).name}:{tb.tb_lineno})")
