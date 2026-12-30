"""Hosted, offline comparisons. Only fixed labels and aggregate metrics leave the runner."""
import json
import os
from hashlib import sha256
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic
from zipfile import ZipFile

from homesafe import compare, inventory, run
from homesafe_profile import COMMANDS, REVISION

LINT = ["lint", ":androidApp", "--variant", "debug", "--once", "--locked", "--offline", "--json"]
# One new file in a module that only the app uses, and one in a module below all others. Lint warns about both.
EDITS = {"leaf": "features/atlas", "core": "core-model"}


def order(names, index):
    return names if index % 2 == 0 else names[::-1]


def summarize(rows, names):
    result = {}
    for phase in sorted({r["phase"] for r in rows}):
        stats = {}
        for name in names:
            samples = [r for r in rows if (r["phase"], r["tool"]) == (phase, name)]
            stats[name] = dict(seconds=median(r["seconds"] for r in samples),
                               peak_kib=max(r["peak_kib"] for r in samples))
        left, right = [stats[n] for n in names]
        stats["time_delta_pct"] = round(100 * (right["seconds"] / left["seconds"] - 1), 1)
        stats["memory_delta_pct"] = round(100 * (right["peak_kib"] / left["peak_kib"] - 1), 1)
        result[phase] = stats
    return result


def invoke(root, env, command, stage):
    # GNU time reports the largest individual process RSS, not a sum over JVMs.
    memory = root.parent / "rss"
    start = monotonic()
    output = run(root, env, ["/usr/bin/time", "-f", "%M", "-o", memory, *command], stage)
    return output, dict(seconds=round(monotonic() - start, 3), peak_kib=int(memory.read_text()))


def apk(root, name, output):
    if name == "gradle":
        path, = (root / "androidApp/build/outputs/apk/debug").glob("*.apk")
    else:
        report = json.loads(output)
        path = root / ".tandoor/debug/androidApp/androidApp-debug.apk"
        if report.get("ok") is not True or report.get("signed") is not True or root / report["apk"] != path:
            raise ValueError
    if path.resolve(strict=True) != path:
        raise ValueError
    return path


def edit_for_lint(root, phase):
    with (root / EDITS[phase] / "src/commonMain/kotlin/BenchProbe.kt").open("x") as out:
        out.write(f'package benchmark.{phase}\n\nconst val PROBE = "/sdcard/{phase}"\n')


def lint_files(root, output):
    report = json.loads(output)
    reports = report["reports"]
    if (report.get("ok") is not True or report.get("vital") is not False or
            len({r["module"] for r in reports}) != 17 or any(r["ok"] is not True for r in reports)):
        raise ValueError
    files = list(root.glob(".tandoor/debug/*/lint/results.*"))
    if sum(p.suffix == ".xml" for p in files) != 17:
        raise ValueError
    return {p.relative_to(root): sha256(p.read_bytes()).digest() for p in files}


def lint_notes(output):
    """Why Tandoor keeps no result. These name libraries and variables, but nothing of the project."""
    return sorted({w.split("because ", 1)[1] for w in json.loads(output)["warnings"] if "lint runs each time, because " in w})


def measure(suite, work):
    source = Path("source").resolve()
    binaries = Path(os.environ["RUNNER_TEMP"])
    env = {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "HOME", "ANDROID_HOME", "TANDOOR_STORE",
                                     "GRADLE_USER_HOME", "TANDOOR_CMDLINE_TOOLS", "TANDOOR_THREADS", "TANDOOR_HEAP")}
    env.update(LANG="C.UTF-8", TANDOOR_CACHE="off", TANDOOR_STRICT_IMPORT="1")
    if run(source, env, ["git", "rev-parse", "HEAD"], "revision").decode().strip() != REVISION:
        raise ValueError
    archive = work / "source.tar"
    run(source, env, ["git", "archive", "-o", archive, REVISION], "archive")
    root = work / "app"

    def fresh():
        if root.exists():
            shutil.rmtree(root)
        root.mkdir()
        run(root, env, ["tar", "-xf", archive], "unpack")

    if suite == "debug":
        commands = {"gradle": [x for x in COMMANDS["gradle"] if x != "--profile"] +
                    ["-Pkotlin.compiler.execution.strategy=in-process"],
                    "tandoor": [binaries / "harness", *COMMANDS["tandoor"][1:]]}
        phases = ("cold", "warm", "incremental")
    else:
        commands = {n: [binaries / n, *LINT] for n in ("baseline", "candidate")}
        phases = ("cold", "warm", *EDITS)
    names = list(commands)
    rows = []
    references = {}
    for name, cmd in commands.items():
        fresh()
        print("Preparing dependencies", name)
        run(root, env, [x for x in cmd if x != "--offline"], name + " preparation")
    for index in range(2):
        saved = {}
        for name in order(names, index):
            fresh()
            lock = (root / "tandoor.lock").read_bytes()
            for phase in phases:
                print("Measuring", index + 1, name, phase)
                if phase == "incremental":
                    edit = root / "core-model/src/commonMain/kotlin/BenchProbe.kt"
                    with edit.open("x") as out:
                        out.write("package benchmark\nclass BenchProbe\n")
                if phase in EDITS:
                    edit_for_lint(root, phase)
                output, stats = invoke(root, env, commands[name], name + " " + phase)
                if (root / "tandoor.lock").read_bytes() != lock:
                    raise ValueError
                if suite == "lint":
                    reports = lint_files(root, output)
                    # The baseline remembers nothing, so after an edit this compares with a full analysis as well.
                    if references.setdefault(phase, reports) != reports:
                        raise ValueError
                    if name == "candidate":
                        stats["reused"] = json.loads(output)["reused"]
                        print("Reused", stats["reused"], "of 17 reports", *lint_notes(output))
                else:
                    path = apk(root, name, output)
                    if phase == "incremental":
                        with ZipFile(path) as z:
                            inventory(z, b"Lbenchmark/BenchProbe;")
                    target = work / (name + "-" + phase + ".apk")
                    shutil.copyfile(path, target)
                    saved[name, phase] = target
                    if name == "tandoor" and phase == "warm" and path.read_bytes() != saved[name, "cold"].read_bytes():
                        raise ValueError
                rows.append(dict(tool=name, phase=phase, pair=index + 1, **stats))
        if suite == "debug":
            for phase in phases:
                print("Checking APK parity", phase)
                compare(saved["gradle", phase], saved["tandoor", phase], env)
            # A clean rebuild must reproduce the edited Tandoor APK exactly.
            fresh()
            (root / "core-model/src/commonMain/kotlin/BenchProbe.kt").write_text("package benchmark\nclass BenchProbe\n")
            clean = run(root, env, commands["tandoor"], "clean verification")
            if apk(root, "tandoor", clean).read_bytes() != saved["tandoor", "incremental"].read_bytes():
                raise ValueError
        else:
            if references["warm"] != references["cold"] or any(
                    references[a] == references[b] for a, b in (("cold", "leaf"), ("leaf", "core"))):
                raise ValueError
            print("Checking the edited reports against a clean run")
            fresh()
            for phase in EDITS:
                edit_for_lint(root, phase)
            if lint_files(root, run(root, env, commands["candidate"], "clean verification")) != references["core"]:
                raise ValueError
    return names, rows


def main(suite):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or suite not in ("debug", "lint"):
        raise ValueError
    with TemporaryDirectory() as temp:
        names, rows = measure(suite, Path(temp).resolve())
    summary = summarize(rows, names)
    metrics = dict(source=REVISION, harness=os.environ["GITHUB_SHA"], suite=suite, samples=rows,
                   summary=summary, cpu_count=os.cpu_count(), image=os.getenv("ImageVersion"))
    Path("metrics.json").write_text(json.dumps(metrics, indent=2))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(f"## {names[1]} compared with {names[0]} · two alternating pairs", file=out)
        print("Median seconds and maximum individual process RSS in MiB. Positive deltas are worse.", file=out)
        print(f"|Phase|{names[0]} s|{names[1]} s|Time change|{names[0]} MiB|{names[1]} MiB|Memory change|", file=out)
        print("|---|---:|---:|---:|---:|---:|---:|", file=out)
        for phase, stats in summary.items():
            a, b = [stats[n] for n in names]
            print(f"|{phase}|{a['seconds']:.2f}|{b['seconds']:.2f}|{stats['time_delta_pct']:+}%|"
                  f"{a['peak_kib']/1024:.0f}|{b['peak_kib']/1024:.0f}|{stats['memory_delta_pct']:+}%|", file=out)
            for key in ("time_delta_pct", "memory_delta_pct"):
                if stats[key] > 10:
                    print(f"::warning::{phase} {key} increased by {stats[key]}%")
        reused = {phase: sorted({r["reused"] for r in rows if r["phase"] == phase and "reused" in r}) for phase in summary}
        if any(reused.values()):
            print("\nReports reused by the candidate, of 17:", ", ".join(f"{p} {'/'.join(map(str, n))}" for p, n in reused.items()), file=out)


if __name__ == "__main__":
    try:
        main(sys.argv[1])
    except Exception:
        sys.exit("Benchmark failed during the last logged phase. No build output published.")
