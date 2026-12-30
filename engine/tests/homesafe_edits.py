"""Hosted profile of optimized HomeSafe builds. Only numeric metrics and fixed labels leave the runner."""
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import sys
from tempfile import TemporaryDirectory
from threading import Thread, Event
from time import monotonic

from homesafe import run
from homesafe_benchmark import environment, prepare_locked, VARIANT
from homesafe_bench import apk, add_probe, build_commands, REVISION
from homesafe_tune import timed


def analyze(graph):
    totals, counts = Counter(), Counter()
    paths = {}
    labels = {"generate", "resources", "res", "kotlin", "javac", "ksp", "manifest", "link", "java files",
              "profile rules", "shrink", "small resources", "library dex", "profile", "compose mapping", "apk",
              "hilt", "assets", "locale config", "binding", "layouts", "step", "index", "sql"}
    for i, deps, name, start, took in sorted(graph, key=lambda r: r[0]):
        kind = name if name in labels else "other"
        counts[kind] += 1
        totals[kind] += took
        cost, path = max((paths[d] for d in deps), default=(0, []))
        paths[i] = (cost+took, path+[(kind, round(took, 3))])
    cost, path = max(paths.values())
    shrink, = [r for r in graph if r[2] == "shrink"]
    before, during = shrink[3:]
    after = max(r[3]+r[4] for r in graph) - before - during
    return dict(steps={k:[counts[k],round(totals[k],3)] for k in totals}, path=path, path_s=round(cost,3),
                before=round(before,3), shrink=round(during,3), after=round(after,3))


def sample(root, done, workers, start):
    ticks = os.sysconf("SC_CLK_TCK")
    while not done.wait(0.25):
        try:
            pid = int((root / ".tandoor" / VARIANT / "worker.pid").read_text())
            proc = Path("/proc") / str(pid)
            stat = (proc / "stat").read_text().rsplit(")",1)[1].split()
            cpu = (int(stat[11])+int(stat[12]))/ticks
            now = round(monotonic()-start, 2)
            worker = workers.setdefault(pid, dict(first=now, threads={}))
            worker.update(last=now, cpu=cpu)
            for f in (proc/"task").glob("*/stat"):
                name, fields = f.read_text().rsplit(")",1)
                fields = fields.split()
                name = name.partition("(")[2]
                kind = next((n for n in ("d8","C2","C1","GC Thread","step","VM Thread") if name.startswith(n)), "other")
                worker["threads"][f.parent.name] = (kind, int(fields[11])+int(fields[12]))
        except (ValueError, OSError):
            continue


def build(root, env, command, phase):
    work = root.parent
    graph = work / "graph.json"
    workers, done = {}, Event()
    thread = Thread(target=sample, args=(root, done, workers, monotonic()), daemon=True)
    thread.start()
    try:
        options = f"-Xlog:gc:file={work}/gc-%p.log"
        output, stats, low = timed(root, dict(env,TANDOOR_PROFILE_GRAPH=str(graph),TANDOOR_JAVA_OPTIONS=options), command, phase)
    finally:
        done.set()
        thread.join()
    result = analyze(json.loads(graph.read_bytes()))
    for pid, worker in workers.items():
        times = Counter()
        for kind, ticks in worker.pop("threads").values():
            times[kind] += ticks
        worker["cpu_by_kind"] = {k: round(t/os.sysconf("SC_CLK_TCK"),2) for k,t in times.items()}
        log = work / f"gc-{pid}.log"
        if log.exists():
            pauses = re.findall(r"Pause .*? ([0-9.]+)ms",log.read_text())
            worker.update(pauses=len(pauses),gc_s=round(sum(map(float,pauses))/1000,3))
    path = apk(root,"tandoor",output,VARIANT)
    result.update(phase=phase, **stats, low_mib=low, workers=list(workers.values()), digest=sha256(path.read_bytes()).hexdigest())
    print(phase, stats["seconds"], "s", result["shrink"], "s shrink", flush=True)
    return result


def tier4(factor):
    thresholds = {"Invocation":5000, "MinInvocation":600, "Compile":15000, "BackEdge":40000}
    return " ".join(f"-XX:Tier4{k}Threshold={v*factor}" for k,v in thresholds.items())


SCREEN = {
    "edit-jit": {"tier4x2":tier4(2), "tier4x4":tier4(4), "tier4x8":tier4(8), "ci2":"-XX:CICompilerCount=2"},
    "edit-inlining": {"inline6":"-XX:MaxInlineLevel=6","freq100":"-XX:FreqInlineSize=100","tier4x16":tier4(16),"scale4":"-XX:CompileThresholdScaling=4"},
    "edit-gc": {"initial":"-Xms6g", "parallel2":"-XX:ParallelGCThreads=2", "young":"-XX:NewRatio=1", "g1":"-XX:+UseG1GC"},
    "edit-pool": {"pool3":"3", "pool2":"2", "fork":"fork", "pool6":"6"},
}


def screen(work, root, env, command, original):
    suite = os.environ["SUITE"]
    saved = work / "saved"
    out = root / ".tandoor"
    shutil.copytree(out,saved)
    add_probe(root,VARIANT)
    edits, reference = [], None
    for setting in ["before",*SCREEN[suite],"after"]:
        shutil.rmtree(out)
        shutil.copytree(saved,out)
        opts = dict(env,TANDOOR_SCREEN_START=str(work / "startup"))
        if setting in SCREEN[suite]:
            opts["TANDOOR_SCREEN_POOL" if suite == "edit-pool" else "TANDOOR_SCREEN_JVM"] = SCREEN[suite][setting]
        print("Testing",setting,flush=True)
        sample = build(root,opts,command,setting)
        sample["startup_ms"] = int((work / "startup").read_text())
        reference = reference or sample["digest"]
        if sample["digest"] != reference or reference == original:
            raise ValueError
        edits.append(sample)
    return edits


def measure(work):
    source = Path("source").resolve()
    env = environment(work, {k:os.environ[k] for k in ("PATH","JAVA_HOME","ANDROID_HOME","TANDOOR_CMDLINE_TOOLS")})
    env.update(TANDOOR_THREADS="4", TANDOOR_HEAP="6g")
    if run(source, env, ["git","rev-parse","HEAD"],"revision").decode().strip() != REVISION:
        raise ValueError
    archive, root = work / "source.tar", work / "app"
    run(source, env, ["git","archive","-o",archive,REVISION],"archive")
    command = build_commands(Path(os.environ["RUNNER_TEMP"]),VARIANT)["tandoor"]
    def fresh():
        if root.exists():
            shutil.rmtree(root)
        root.mkdir()
        run(root,env,["tar","-xf",archive],"unpack")
        prepare_locked(root)
    fresh()
    prep = run(root,env,[a for a in command if a!="--offline"],"prepare")
    if os.environ["SUITE"] in SCREEN:
        original = sha256(apk(root,"tandoor",prep,VARIANT).read_bytes()).hexdigest()
        return screen(work,root,env,command,original)
    fresh()
    cold = build(root,env,command,"cold")
    add_probe(root,VARIANT)
    edit = build(root,env,command,"edit")
    return [cold,edit]


if __name__ == "__main__":
    try:
        if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
            raise ValueError
        with TemporaryDirectory() as tmp:
            rows = measure(Path(tmp).resolve())
        Path("metrics.json").write_text(json.dumps(dict(source=REVISION,harness=os.environ["GITHUB_SHA"],samples=rows),indent=2))
    except Exception as e:
        sys.exit(f"Profile failed ({type(e).__name__})")
