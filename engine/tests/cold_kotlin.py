"""Full builds with only downloads present. Both Tandoors run the same task and Gradle uses its tuned clean race settings."""
from hashlib import sha256
import json
import os
from pathlib import Path
import sys
from time import monotonic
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
    if (not data["ok"] or not data["signed"] or
            not all(results[k][0] for k in ("classes", "metadata", "lookups", "dex")) or
            (os.environ["CASE"] == "stability" and not results["reports"][0])):
        raise race.Failed("missing compiler output")
    return results


def timed(tool, engine):
    if tool == "gradle":
        return race.clean(tool)
    done, flags = Event(), set()
    def sample():
        while not done.wait(0.5):
            try:
                pid = int((race.APP / ".tandoor/debug/worker.pid").read_text())
                args = (Path("/proc") / str(pid) / "cmdline").read_bytes().split(b"\0")
            except (OSError, ValueError):
                continue
            flags.update(f.decode() for f in args if f.startswith(b"-XX:C1MaxInlineSize="))
            if b"-XX:TieredStopAtLevel=1" in args:
                flags.add("c1")
            if b"-XX:FreqInlineSize=40" in args and b"-XX:Tier4CompileThreshold=60000" in args:
                flags.add("later4")
    thread = Thread(target=sample, daemon=True)
    thread.start()
    try:
        output, stats = race.clean(tool, engine=engine)
    finally:
        done.set()
        thread.join()
    stats["jit"] = sorted(flags)
    expected = {"later4"}
    if engine == "tandoor":
        expected.add("-XX:C1MaxInlineSize=15")
    if flags != expected:
        raise race.Failed("incorrect JIT settings")
    return output, stats


def main():
    begin = monotonic()
    race.prepare()
    setup = round(monotonic() - begin, 3)
    app, case, *_ = race.config()
    runner = int(os.environ["RUNNER_INDEX"])
    race.fresh("gradle")
    _, gradle_download = race.build("gradle", False)
    race.stop_all()
    # Count compiler loads off the clock. Share the same debug keystore.
    race.fresh("tandoor")
    env = dict(race.environment("tandoor"), TANDOOR_JAVA_OPTIONS=f"-Xlog:class+load=info:file={race.RACE}/compiler-%p.log")
    output, candidate_download = race.measured(race.APP, env, race.command("tandoor", False), "compiler probe")
    race.stop_all()
    loads = sum(f.read_bytes().count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:") for f in race.RACE.glob("compiler-*.log"))
    print("Cold candidate compiler loads", loads, flush=True)
    first = outputs(output)
    print("File counts", {k: v[0] for k, v in first.items() if k != "apk"}, flush=True)
    result = dict(app=app, case=case, runner=runner, cpu=race.cpu_model(), memory_mib=race.memory_total(),
                  setup=setup, gradle_download=gradle_download, candidate_download=candidate_download,
                  loads=loads, counts={k: v[0] for k, v in first.items() if k != "apk"}, samples=[], differences=[])
    first = None
    for i in range(3):
        order = ["main", "tandoor", "gradle"]
        if (runner + i) % 2:
            order.reverse()
        for name in order:
            tool = "gradle" if name == "gradle" else "tandoor"
            print("Round", i+1, name, flush=True)
            output, stats = timed(tool, name)
            race.stop_all()
            race.keep(tool, output)
            if tool == "tandoor":
                current = outputs(output)
                first = first or current
                if current != first:
                    raise race.Failed("different " + ", ".join(k for k in first if first[k] != current[k]))
                sums = {}
                steps = json.loads(output)["steps"]
                stats["steps"] = len(steps)
                stats["resources"] = [round(s["seconds"], 3) for s in steps if s["step"] == ":resources kotlin"]
                for step in steps:
                    kind = race.kind_of(step["step"])
                    sums[kind] = round(sums.get(kind, 0) + step["seconds"], 2)
                stats["totals"] = {k: sums.get(k, 0) for k in ("Kotlin", "D8")}
            result["samples"].append(dict(round=i+1, name=name, **stats))
            print(result["samples"][-1], flush=True)
            Path("pairs.json").write_text(json.dumps(result, indent=1))
        notes = race.check(race.environment("tandoor"))
        result["differences"].append(len(notes))
        print("Gradle comparison notes", len(notes))
        Path("pairs.json").write_text(json.dumps(result, indent=1))
    if any(result["differences"]):
        raise race.Failed("Gradle comparison notes require review")
    if loads != 1:
        raise race.Failed("one compiler expected")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        tb = error.__traceback__
        while tb.tb_next:
            tb = tb.tb_next
        sys.exit(f"{type(error).__name__} {error if isinstance(error, race.Failed) else ''} ({Path(tb.tb_frame.f_code.co_filename).name}:{tb.tb_lineno})")
