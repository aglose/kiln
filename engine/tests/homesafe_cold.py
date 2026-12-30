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
import secrets
BUNDLE = False
SETTINGS = {
"kotlin": {"no-ic":"", "split":"", "session":"", "no-lookups":""},
"c1": {"inline70":"-XX:C1MaxInlineSize=70", "inline20":"-XX:C1MaxInlineSize=20", "early":"-XX:CompileThresholdScaling=0.25", "late":"-XX:CompileThresholdScaling=4"},
"c2": {"c2":"-XX:TieredStopAtLevel=4", "small":"-XX:TieredStopAtLevel=4 -XX:FreqInlineSize=100", "tiny":"-XX:TieredStopAtLevel=4 -XX:FreqInlineSize=40", "delayed":"-XX:TieredStopAtLevel=4 -XX:FreqInlineSize=100 -XX:Tier4InvocationThreshold=40000 -XX:Tier4MinInvocationThreshold=4800 -XX:Tier4CompileThreshold=60000 -XX:Tier4BackEdgeThreshold=320000"},
"gc": {"young":"-XX:NewRatio=1", "initial":"-Xms6g", "two":"-XX:ParallelGCThreads=2", "g1":"-XX:-UseParallelGC -XX:+UseG1GC"}
}
SET=SETTINGS[sys.argv[1]]
REVISION = "915a19c197659afcdc3ea7a8fa997384a8fb5baa"
if BUNDLE:
    VARIANT = "release"

PACKAGE = "com.meticulouscreations.homesafe"
ABIS = ("arm64-v8a", "armeabi-v7a", "x86", "x86_64")
KEY = ("ANDROID_KEYSTORE_FILE", "ANDROID_KEYSTORE_PASSWORD", "ANDROID_KEY_ALIAS", "ANDROID_KEY_PASSWORD")


def services():
    return json.dumps({"project_info": {"project_number": "123456789", "project_id": "synthetic"}, "client": [
        {"client_info": {"mobilesdk_app_id": f"1:123456789:android:{name}", "android_client_info": {"package_name": package}},
         "api_key": [{"current_key": f"synthetic-{name}"}]}
        for name, package in (("debug", PACKAGE + ".debug"), ("release", PACKAGE))]})





def analyze(graph):
    totals, counts = Counter(), Counter()
    paths = {}
    labels = {"generate", "resources", "res", "kotlin", "javac", "ksp", "manifest", "link", "java files",
              "profile rules", "shrink", "small resources", "library dex", "profile", "compose mapping", "apk",
              "bundle", "hilt", "assets", "locale config", "binding", "layouts", "step", "index", "sql"}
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
    timeline = sorted((round(start,3), name, round(took,3), i, deps) for i,deps,name,start,took in graph if name in ("kotlin","javac","ksp","link","profile rules","shrink","bundle","apk"))
    return dict(timeline=timeline,steps={k:[counts[k],round(totals[k],3)] for k in totals}, path=path, path_s=round(cost,3),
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
        options = f"-Xlog:gc:file={work}/gc-%p.log "+SET.get(phase,"")
        output, stats, low = timed(root, dict(env,TANDOOR_TRIAL=phase,TANDOOR_PROFILE_GRAPH=str(graph),TANDOOR_JAVA_OPTIONS=options), command, phase)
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
    result["fetch"] = json.loads(graph.with_suffix(".fetch").read_bytes())
    log = (root / ".tandoor" / VARIANT / "worker.log").read_text()
    result["compilers"] = re.findall(r"New compiler ([:0-9 ]+)",log)
    digest = sha256()
    count = 0
    at = root/".tandoor"/VARIANT
    for path in sorted(at.rglob("*.class")):
        if "kotlin" in path.parts or "javac" in path.parts:
            digest.update(str(path.relative_to(at)).encode())
            digest.update(path.read_bytes())
            count+=1
    result.update(phase=phase, **stats, low_mib=low, workers=list(workers.values()), count=count, digest=digest.hexdigest())
    print(phase, stats["seconds"], "s", result["before"], "s pre-shrink", count,"classes",flush=True)
    return result


def measure(work):
    source = Path("source").resolve()
    env = environment(work, {k:os.environ[k] for k in ("PATH","JAVA_HOME","ANDROID_HOME","TANDOOR_CMDLINE_TOOLS")})
    env.update(TANDOOR_THREADS="4", TANDOOR_HEAP="6g")
    if run(source, env, ["git","rev-parse","HEAD"],"revision").decode().strip() != REVISION:
        raise ValueError
    archive, root = work / "source.tar", work / "app"
    run(source, env, ["git","archive","-o",archive,REVISION],"archive")
    command = [Path(os.environ["RUNNER_TEMP"])/"harness","build",":androidApp","--variant",VARIANT,"--once","--locked","--json","--offline"]
    if BUNDLE:
        command.append("--bundle")
        bare=env
        password, store = secrets.token_hex(16), work / "throwaway.p12"
        keyed = dict(bare, **dict(zip(KEY, (str(store), password, "temp", password))))
        run(work, keyed, ["keytool", "-genkeypair", "-keystore", store, "-storepass:env", KEY[1], "-alias", "temp", "-storetype", "PKCS12",
                          "-keyalg", "RSA", "-keysize", "2048", "-dname", "CN=Release check", "-validity", "10000"], "throwaway key")
        env=keyed
    def fresh():
        if root.exists():
            shutil.rmtree(root)
        root.mkdir()
        run(root,env,["tar","-xf",archive],"unpack")
        if BUNDLE:
            (root / "androidApp/google-services.json").write_text(services())
        else:
            prepare_locked(root)
    fresh()
    empty=build(root,env,[a for a in command if a!="--offline"],"empty")
    rows=[empty]
    for phase in ["before", *SET, "after"]:
        fresh()
        try:
            rows.append(build(root,env,command,phase))
        except Exception as e:
            print(phase,type(e).__name__,flush=True)
            rows.append(dict(phase=phase,error=type(e).__name__))
    return rows


if __name__ == "__main__":
    try:
        if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
            raise ValueError
        with TemporaryDirectory() as tmp:
            rows = measure(Path(tmp).resolve())
        Path("metrics.json").write_text(json.dumps(dict(source=REVISION,harness=os.environ["GITHUB_SHA"],samples=rows),indent=2))
    except Exception as e:
        sys.exit(f"Profile failed ({type(e).__name__})")
