"""Warm HotSpot tier-4 policy screen on the public KotlinConf structural workload."""
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

import local_race as race
from local_structure import CASES, marker


# Vary one policy at a time. No thread-count or inlining changes.
POLICIES = {
    "default": (),
    "feedback": ("-XX:Tier4LoadFeedback=1",),
    "later": ("-XX:Tier4InvocationThreshold=20000", "-XX:Tier4MinInvocationThreshold=2400",
              "-XX:Tier4CompileThreshold=60000", "-XX:Tier4BackEdgeThreshold=160000"),
}
# Each policy appears once per block and once in each position.
BLOCKS = (("default", "feedback", "later"),
          ("feedback", "later", "default"),
          ("later", "default", "feedback"))


def cpu(pid):
    # Linux thread CPU at the boundaries of each request. JVM compiler
    # threads which exit before the second sample cannot be accounted for.
    result = {}
    for file in Path(f"/proc/{pid}/task").glob("*/stat"):
        try:
            raw = file.read_text()
        except (FileNotFoundError, ProcessLookupError):
            continue
        before, after = raw.rsplit(") ", 1)
        name = before.split("(", 1)[1]
        kind = next((s for s in ("C1", "C2") if name.startswith(s + " CompilerThr")), "other")
        fields = after.split()
        result[(file.parent.name, fields[19], kind)] = int(fields[11]) + int(fields[12])
    assert result
    return result


def usage(before, after):
    ticks = Counter()
    counts = Counter()
    for thread, value in after.items():
        counts[thread[2]] += 1
        ticks[thread[2]] += value - before.get(thread, 0)
    return dict(cpu_s={k: round(v / os.sysconf("SC_CLK_TCK"), 3) for k, v in ticks.items()},
                threads=dict(counts))


def production(out):
    files = {}
    for name in ("names", "kotlin", "javac"):
        for entry in (out / "debug").rglob(name):
            rel = entry.relative_to(out)
            if any(s.endswith("@test") or s in ("ic", "kotlin-previous", "kotlin-saving") for s in rel.parts):
                continue
            for f in [entry] if entry.is_file() else entry.rglob("*"):
                if f.is_file() and (name == "names" or f.suffix in (".class", ".kotlin_module")):
                    files[str(f.relative_to(out))] = race.sha256(f)
    assert any(f.endswith(".class") for f in files)
    assert any(f.endswith(".kotlin_module") for f in files)
    assert any(f.endswith("/names") for f in files)
    return files


def record(row):
    rows.append(row)
    print("sample", row, flush=True)
    Path("metrics.json").write_text(json.dumps(dict(samples=rows, failures=failures), indent=1))


def check(case, data, row):
    references = dict(apk=race.sha256(arm.root / data["apk"]), warnings=data["warnings"], files=production(out))
    # Require the same scheduled work in each incremental run. A fresh
    # output directory must rebuild the full graph instead.
    if setting != "clean":
        references["steps"] = sorted(s["step"] for s in data["steps"])
    row.update(sha256=references["apk"], files=len(references["files"]), warnings=len(data["warnings"]),
               warning_sha=hashlib.sha256(json.dumps(data["warnings"], sort_keys=True).encode()).hexdigest())
    first = expected.setdefault(case, references)
    diff = [key for key, value in references.items() if first[key] != value]
    if diff:
        if "files" in diff:
            a, b = first["files"], references["files"]
            delta = sorted(k for k in a.keys() | b.keys() if a.get(k) != b.get(k))
            row.update(changed=len(delta), examples=delta[:3])
        if "warnings" in diff:
            a, b = first["warnings"], references["warnings"]
            row["first_warning_difference"] = next((i for i, (x,y) in enumerate(zip(a,b)) if x != y), min(len(a),len(b)))
        failures.append([setting, case, diff])
        print("mismatch", failures[-1], flush=True)
    record(row)


def reset():
    for path, previous in pristine.items():
        if path.read_bytes() != previous:
            path.write_bytes(previous)


def observe(root, env, args):
    before = cpu(pid) if pid else {}
    stdout, row = original_run(root, env, args)
    data = json.loads(stdout)
    observe.data = data
    if setting != "clean" and case != "restart":
        current = int((out / "debug/worker.pid").read_text())
        assert pid is None or pid == current
        after = cpu(current)
        row.update(usage(before, after))
        sent = Path(f"/proc/{current}/cmdline").read_bytes().split(b"\0")
        tuning = [a.decode() for a in sent if a.startswith((b"-XX:Tier4", b"-XX:CICompilerCount="))]
        assert tuning == list(options), tuning
    return stdout, row


def session():
    global case, pid
    reset()
    start = time.monotonic()
    subprocess.run(["cp", "-a", "--reflink=auto", seed, out], check=True)
    print("restored seed", round(time.monotonic() - start, 3))
    arm.env["TANDOOR_JAVA_OPTIONS"] = " ".join(options)
    arm.hashes.clear()
    pid = None
    try:
        for case in ["restart", "warm", "unchanged", *CASES]:
            label = None
            if case == "warm":
                arm.edits.change("app-body", 51)
                label = "local_app_51_body"
            if case in CASES:
                arm.edits.structure.change(case, 1)
                label = marker(case, 1)
            row = arm.build(case, 1, marker=label, same="warm" if case == "unchanged" else None)
            data = observe.data
            if case == "restart":
                assert not data["steps"]
            if case == "warm":
                pid = int((out / "debug/worker.pid").read_text())
            if case in CASES:
                calls = [s for s in data["steps"] if s["step"].endswith(" kotlin")]
                assert calls and not any(s["why"].startswith("restored") for s in calls)
                if case.startswith("middle-"):
                    assert any(s["step"] == ":app:shared kotlin" and "full compilation" in s["why"] for s in calls)
            check(case, data, dict(setting=setting, case=case, **row))
    finally:
        arm.stop()
    shutil.rmtree(out)


if __name__ == "__main__":
    assert os.environ["APP"] == "kotlinconf" and os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
    temp = Path(os.environ["RUNNER_TEMP"])
    arm = race.prepare_projects("kotlinconf", temp, True)["main"]
    arm.env["TANDOOR_CACHE"] = "off"
    out = Path(arm.env["TANDOOR_OUT"])
    seed = temp / "seed"
    pristine = {f: f.read_bytes() for f in [arm.edits.files["app"], arm.edits.preview, *arm.edits.structure.files.values()]}
    expected, rows, failures = {}, [], []
    start = time.monotonic()
    arm.warm()
    record(dict(setting="setup", case="prime-and-test", seconds=round(time.monotonic() - start, 3)))
    out.rename(seed)
    original_run = race.run
    race.run = observe
    for i, block in enumerate(BLOCKS, 1):
        for label in block:
            setting = f"{i}-{label}"
            options = POLICIES[label]
            session()

    # Identical project and output paths for the offline clean references.
    race.run = original_run
    setting = "clean"
    reset()
    arm.env.pop("TANDOOR_JAVA_OPTIONS")
    arm.edits.change("app-body", 51)
    for case in CASES:
        arm.edits.structure.change(case, 1)
        assert not out.exists()
        args = race.command(arm.project, "main", "project", False, True)
        stdout, row = race.run(arm.root, arm.env, args + ["--once"])
        data = json.loads(stdout)
        assert data["ok"] and data["signed"] and (arm.root / "tandoor.lock").read_bytes() == arm.lock
        race.check_marker(arm.root / data["apk"], marker(case, 1), r"classes\d*\.dex")
        check(case, data, dict(setting=setting, case=case, **row))
        shutil.rmtree(out)
    assert not failures, failures
    assert len(rows) == 1 + len(BLOCKS) * len(POLICIES) * (3 + len(CASES)) + len(CASES)
    from statistics import median
    for name in [*CASES, "session"]:
        times = {}
        for label in POLICIES:
            times[label] = [round(sum(s["seconds"] for s in rows if s["setting"] == f"{i}-{label}"
                                      and s["case"] in (CASES if name == "session" else (name,))), 4)
                            for i in range(1, len(BLOCKS) + 1)]
        print(name, times, "paired percent", {
            k: round(median((b / a - 1) * 100 for a, b in zip(times["default"], v)), 2)
            for k, v in times.items() if k != "default"
        })
