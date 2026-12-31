"""Offline APK and bundle races. Timings and counts only."""
from hashlib import sha256
from pathlib import Path
from threading import Event, Thread
import json, os, shutil, sys, time
import clean_race as race
import r8_jit
import homesafe_defaults as limits

def capture(report):
    files, warnings = r8_jit.outputs(report, signed=race.config()[0] == race.HOMESAFE)
    root = race.APP / ".tandoor"
    for f in root.rglob("*"):
        if (f.suffix in (".class", ".kotlin_module", ".kotlin_builtins", ".dex", ".dm") or
                "lint-vital" in f.parts and f.name in ("results.xml", "results.sarif")) and f.is_file():
            files[f.relative_to(race.APP)] = sha256(f.read_bytes()).digest()
    if any(not any(p.suffix == suffix for p in files) for suffix in (".class", ".kotlin_module", ".dex")):
        raise race.Failed("missing compiler output")
    if race.config()[0] == race.HOMESAFE:
        reports = {f.relative_to(race.RACE): sha256(f.read_bytes()).digest()
                   for f in (race.RACE / "stability").rglob("stability-info.json")}
        if len(reports) != 11:
            raise race.Failed("missing analyzer reports")
        files.update(reports)
    return files, warnings

def build(name, online=False, small=False):
    tool = "gradle" if name == "gradle" else "tandoor"
    race.fresh(tool)
    race.forget_derived()
    race.settle()
    variant = race.config()[3]
    done, flags, compilers = Event(), set(), {}
    def sample():
        while not done.wait(0.3):
            try:
                pid = int((race.APP / ".tandoor" / variant / "worker.pid").read_text())
                args = (Path("/proc") / str(pid) / "cmdline").read_bytes().split(b"\0")
            except (OSError, ValueError):
                continue
            if b"-XX:FreqInlineSize=100" in args:
                if b"-XX:TieredStopAtLevel=1" in args:
                    flags.add("C1")
                elif all(b"-XX:Tier4" + k + b"Threshold=" + n in args for k, n in
                         ((b"Invocation",b"80000"), (b"MinInvocation", b"9600"), (b"Compile",b"240000"), (b"BackEdge",b"640000"))):
                    flags.add("x16")
                elif not any(arg.startswith(b"-XX:Tier4") for arg in args):
                    flags.add("default")
                else:
                    flags.add("unknown")
            elif not flags and b"tandoor.Worker" in args:
                compilers[pid] = "C1" if b"-XX:TieredStopAtLevel=1" in args else "tiered"
    watch = Thread(target=sample, daemon=True)
    watch.start()
    try:
        env = race.environment(tool)
        log = race.RACE / ("guard" if small else name)
        if tool == "tandoor" and (online or small):
            env["TANDOOR_JAVA_OPTIONS"] = f"-Xlog:class+load=info:file={log}-%p.log"
        command = race.command(tool, not online, engine=name)
        if small:
            limits.SCOPE = ["MemoryMax=8G", "MemorySwapMax=0", "CPUQuota=200%"]
            events = race.RACE / "events"
            command = limits.scoped(command, env, events)
        output, stats = race.measured(race.APP, env, command, "build")
    finally:
        done.set()
        watch.join()
        race.stop_all()
    if tool == "tandoor":
        data = json.loads(output)
        shrink, = (s for s in data["steps"] if s["step"].endswith(" shrink"))
        stats.update(other=round(stats["seconds"] - shrink["seconds"], 3), shrink=round(shrink["seconds"], 3),
                     flags=sorted(flags), kotlin=list(compilers.values()), warnings=len(data["warnings"]),
                     settings=data["settings"], steps=len(data["steps"]))
        expected = "default" if small else "C1" if name in ("c1", "both") else "x16"
        if flags != {expected} or list(compilers.values()) != ["C1"]:
            print("Observed", stats, flush=True)
            raise race.Failed("unexpected JVM flags")
        if online or small:
            stats["loads"] = sum(f.read_bytes().count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:")
                                 for f in race.RACE.glob(f"{log.name}-*.log"))
        if small:
            if limits.killed(events.read_text()) or stats["loads"] != 2 or data["settings"]["cpus"] != 2 or data["settings"]["memoryMiB"] != 8192:
                raise race.Failed("small-runner guard")
    return output, stats

def main():
    app, case, *_ = race.config()
    runner = int(os.environ["RUNNER_INDEX"])
    start = time.monotonic()
    if app == race.HOMESAFE:
        from optimized_probe import prepare
        prepare()
    else:
        race.prepare()
    result = dict(app=app, case=case, runner=runner, cpu=race.cpu_model(), memory=race.memory_total(),
                  setup=round(time.monotonic()-start, 2), downloads={}, rows=[], differences=[])
    engines = ["main", "tandoor", "c1", "both"]
    for name in ("main","gradle"):
        output, stats = build(name, True)
        result["downloads"][name] = stats
        if name=="main":
            first = capture(json.loads(output))
            result["files"] = len(first[0])
    # Count compiler loads outside all timed samples.
    output, stats = build("tandoor", True)
    result["probe"] = stats
    probe = capture(json.loads(output))
    r8_jit.compare(first, first, probe)
    print("SETUP", json.dumps(result))
    if result["downloads"]["main"]["loads"] != 2 or stats["loads"] != 1:
        raise race.Failed("unexpected compiler loads")
    for i in range(3):
        order = [*engines,"gradle"]
        if (i+runner)%2:
            order.reverse()
        arms, findings = {}, {}
        for name in order:
            output, stats = build(name)
            print("SAMPLE", i+1, name, json.dumps(stats))
            result["rows"].append(dict(pair=i+1, name=name, **stats))
            tool = "gradle" if name=="gradle" else "tandoor"
            race.keep(tool, output)
            if app == race.HOMESAFE:
                findings[name] = race.stability_reports(tool)
            if tool=="tandoor":
                arms[name] = capture(json.loads(output))
                (race.OUT / tool).rename(race.OUT / ("arm-"+name))
        for name in engines[1:]:
            r8_jit.compare(first, arms["main"], arms[name])
        if findings and not all(f == findings["gradle"] for f in findings.values()):
            raise race.Failed("different stability findings")
        notes = {}
        for name in arms:
            race.wipe(race.OUT / "tandoor")
            (race.OUT / ("arm-"+name)).rename(race.OUT/"tandoor")
            notes[name] = race.check(race.environment("tandoor"))
        if any(notes[name] != notes["main"] for name in engines):
            raise race.Failed("different Gradle comparisons")
        result["differences"].append(len(notes["tandoor"]))
        Path("pairs.json").write_text(json.dumps(result,indent=1))

    if runner == 0 and case=="optimized":
        output, stats = build(engines[-1], small=True)
        print("GUARD", json.dumps(stats))
        r8_jit.compare(first, arms["main"], capture(json.loads(output)))
        result["guard"] = stats
        Path("pairs.json").write_text(json.dumps(result,indent=1))

if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        import traceback
        if os.getenv("APP") == "kotlinconf":
            raise
        sys.exit(f"{type(e).__name__} at {[f.lineno for f in traceback.extract_tb(e.__traceback__)]}")
    finally:
        if os.getenv("RUNNER_ENVIRONMENT") == "github-hosted":
            race.wipe(race.RACE)
