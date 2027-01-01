"""Single hosted screen. The optional recording belongs to the online control only."""
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from threading import Event, Thread
import time
import traceback

import clean_race as race
import r8_jit as parity

RECORDING = race.RACE / "shrink.jfr"
PROFILE = """
        var file = System.getProperty("r8.cost.recording");
        if (file == null) {
            R8.run(b.build(), D8Tool.pool(in));
        } else {
            try (var recording = new Recording()) {
                recording.enable("jdk.ExecutionSample").withPeriod(Duration.ofMillis(10)).withStackTrace();
                recording.enable("jdk.Compilation").withoutThreshold().withoutStackTrace();
                recording.enable("jdk.ObjectAllocationSample").with("throttle", "100/s").withStackTrace();
                recording.enable("jdk.JavaMonitorEnter").withThreshold(Duration.ofMillis(1)).withoutStackTrace();
                recording.enable("jdk.GCPhasePause").withoutThreshold();
                recording.start();
                R8.run(b.build(), D8Tool.pool(in));
                recording.stop();
                recording.dump(Path.of(file));
            }
        }
"""

def instrument():
    def patch(path, before, after):
        source = Path("engine") / path
        text = source.read_text()
        if text.count(before) != 1:
            raise ValueError("unexpected engine source")
        source.write_text(text.replace(before, after))
    marker = 'o.extend(r8.iter().copied().map(String::from));'
    patch('crates/tandoor/src/engine.rs', marker, marker + """
        if shrink && !stays {
            if let Ok(flag) = std::env::var("R8_COST_OPTION") {
                if !flag.is_empty() { o.push(flag); }
            }
        }
    """)
    java = 'worker/src/tandoor/R8Tool.java'
    patch(java, 'import java.io.*;', 'import java.io.*;\nimport java.time.Duration;\nimport jdk.jfr.Recording;')
    patch(java, '() -> R8.run(b.build(), D8Tool.pool(in))', '() -> {' + PROFILE + '}')

def prepare():
    if race.config()[0] == race.HOMESAFE:
        # As in the clean stability test, lock the analyzer overlay for this variant.
        original_environment = race.environment
        def environment(tool):
            env = original_environment(tool)
            if tool == "tandoor":
                env.pop("TANDOOR_STRICT_IMPORT", None)
            return env
        race.environment = environment
        original_prepare = race.prepare_optimized
        def optimized(trees):
            original_prepare(trees)
            sys.path.insert(0, str(race.RACE / "source"))
            from scripts.ci import tandoor_stability_native as native
            jars = race.RACE / "jars"
            jars.mkdir()
            tree = trees["tandoor"]
            tree.rename(race.APP)
            native.overlay(race.APP, race.RACE / "stability", native.artifact(jars, "compose-stability-compiler"))
            race.run(race.APP, environment("tandoor"), [Path(os.environ["RUNNER_TEMP"]) / "engine/tandoor",
                     "lock", ":androidApp", "--variant", race.config()[3]], "lock")
            shutil.rmtree(race.APP / ".tandoor", ignore_errors=True)
            race.APP.rename(tree)
        race.prepare_optimized = optimized
    race.prepare()

def capture(report):
    files, warnings = parity.outputs(report, signed=race.config()[0] == race.HOMESAFE)
    for f in (race.APP / ".tandoor").rglob("*"):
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

def sample(done, seen, policies, flag):
    pid_file = race.APP / ".tandoor" / race.config()[3] / "worker.pid"
    while not done.wait(0.25):
        try:
            proc = Path("/proc") / str(int(pid_file.read_text()))
            args = (proc / "cmdline").read_bytes().split(b"\0")
            if b"-XX:FreqInlineSize=100" not in args:
                continue
            policies.add((parity.jit_flags(args), not flag or flag.encode() in args))
            for f in (proc / "task").glob("*/stat"):
                cmd, _, fields = f.read_text().rpartition(") ")
                name = cmd.partition("(")[2]
                kind = next((p for p in ("C1", "C2", "GC", "VM", "ParGC") if name.startswith(p)), "work")
                seen[f.parent.name] = kind, sum(map(int, fields.split()[11:13])) / os.sysconf("SC_CLK_TCK")
        except (OSError, ValueError):
            pass

def build(name, flag=""):
    app = race.config()[0]
    race.fresh("tandoor")
    race.forget_derived()
    race.settle()
    env = dict(race.environment("tandoor"), R8_COST_OPTION=flag)
    done, seen, policies = Event(), {}, set()
    monitor = Thread(target=sample, args=(done, seen, policies, flag), daemon=True)
    monitor.start()
    try:
        output, stats = race.measured(race.APP, env, race.command("tandoor", name != "fetch"), "build")
    finally:
        done.set()
        monitor.join()
        race.stop_all()
    report = json.loads(output)
    policy = parity.C1 if app == race.KOTLINCONF else parity.DELAYED
    if policies != {(policy, True)}:
        raise ValueError("unexpected JVM options")
    shrink, = (s for s in report["steps"] if s["step"].endswith(" shrink"))
    cpu = Counter()
    for kind, value in seen.values():
        cpu[kind] += value
    result = capture(report)
    print("RESULT", json.dumps(dict(app=app, trial=name, **stats, settings=report["settings"],
          shrink=round(shrink["seconds"], 3), other=round(stats["seconds"] - shrink["seconds"], 3),
          r8_cpu={k: round(v, 2) for k, v in cpu.items()}, files=len(result[0]), warnings=len(result[1]))), flush=True)
    return result

def main():
    app = race.config()[0]
    start = time.monotonic()
    prepare()
    print("SETUP", app, race.cpu_model(), round(time.monotonic() - start, 2), flush=True)
    first = build("fetch", f"-Dr8.cost.recording={RECORDING}")
    try:
        subprocess.run(["java", "-Xmx512m", str(Path(__file__).with_name("R8Samples.java").resolve()),
                        str(RECORDING)], check=True, timeout=120)
    finally:
        RECORDING.unlink(missing_ok=True)
    before = build("control-1")
    flags = ["-XX:C1MaxInlineSize=15"]
    if app == race.KOTLINCONF:
        flags += ["-XX:C1MaxInlineSize=70", "-XX:C1InlineStackLimit=12"]
    else:
        flags += ["-XX:FreqInlineSize=40", "-XX:MaxInlineSize=15"]
    trials = [(f, build(f, f)) for f in flags]
    after = build("control-2")
    # No normalization. If the raw resources log varies, both references must exhibit it.
    debug = Path("r8/resources.txt")
    reference = next((c for c in (after, first) if c[0].get(debug) != before[0].get(debug)), after)
    for name, result in [("fetch", first), ("control-2", after), *trials]:
        print("PARITY", app, name, flush=True)
        parity.compare(reference, before, result)

if __name__ == "__main__":
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise SystemExit("hosted runners only")
    if "instrument" in sys.argv:
        instrument()
    else:
        try:
            main()
        except Exception as e:
            if os.environ.get("APP") == "kotlinconf":
                raise
            sys.exit(f"stopped {type(e).__name__} at {[f.lineno for f in traceback.extract_tb(e.__traceback__)]}")
        finally:
            race.wipe(race.RACE)
