"""HomeSafe debug builds with a third-party compiler plugin, on a hosted runner whose action cache an earlier build filled.

Usage: homesafe_plugin.py SHARD. The Skydoves stability plugin writes a report for each of 11 modules, as in HomeSafe's CI.
`baseline` is the engine before `outputs` and `undeclared` this one with the same project. `declared` names the report folder
as an output. Every measured build is a new checkout with the downloads and with the actions that a first build of the same
setting left. All APKs and all reports must have the same bytes. Only durations, step names of the published revision and
hashes are kept.
"""
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.request import urlopen

import homesafe_benchmark as driver
from homesafe import run
from homesafe_bench import invoke, order

PLUGIN, OUTPUT = "com.skydoves.compose.stability.compiler", "stabilityOutputDir"
JAR = "https://repo.maven.apache.org/maven2/com/github/skydoves/compose-stability-compiler/0.15.0/compose-stability-compiler-0.15.0.jar"
SUM = "c522f110bb8e9d87a19cfa38a4acc7a3920f40bfad6158abf20ee46f9f7aa460"
MODULES = ["app", "kit", "shared", *(f"features/{n}" for n in "atlas car3d charging finance fitness home packages weather".split())]
STEPS = {f":{Path(m).name} kotlin" for m in MODULES}
SETTINGS = {"baseline": ("baseline", False), "undeclared": ("harness", False), "declared": ("harness", True)}
LIMITS = [dict(TANDOOR_THREADS="4", TANDOOR_HEAP="6g"), dict(TANDOOR_THREADS="2", TANDOOR_HEAP="3g")]
ROUNDS = 4


def overlay(root, jar, reports, declared):
    """Turns the plugin on where HomeSafe's own check does."""
    kotlin = 'kotlin { compilerArguments ["-Xexpect-actual-classes"'
    for module in MODULES:
        model = root / module / "tandoor.xdl"
        text = model.read_text()
        if not text.startswith("kmpLibrary {\n") or text.count(kotlin) != 1 or "compilerPlugins" in text:
            raise ValueError("unexpected module")
        (model.parent / "stability.jar").write_bytes(jar)
        options = ["enabled=true", "traceAll=false", "traceAllThreshold=2", "strongSkipping=true"]
        end = f", outputs {json.dumps([OUTPUT])}" if declared else ""
        if not declared:
            options.append(f"{OUTPUT}={reports / module}")
        text = text.replace(kotlin, f'{kotlin}, "-Xcompiler-plugin-order={PLUGIN}>androidx.compose.compiler.plugins.kotlin"')
        plugin = f'  compilerPlugins [{{ id "{PLUGIN}", jar "stability.jar", options {json.dumps(options)}{end} }}]\n'
        model.write_text(text.replace("kmpLibrary {\n", "kmpLibrary {\n" + plugin, 1))


def written(root, reports, declared):
    """The hash of each module's report."""
    found = {}
    for module in MODULES:
        folder = root / ".tandoor/debug" / Path(module).name / "plugins" / PLUGIN / OUTPUT if declared else reports / module
        files = [p for p in folder.rglob("*") if p.is_file()]
        if [p.name for p in files] != ["stability-info.json"]:
            raise ValueError("unexpected reports")
        found[module] = sha256(files[0].read_bytes()).hexdigest()
    return found


def restored(steps, declared, first):
    """How many of all steps came from the action cache. Fails unless the plugin's modules did exactly where they may."""
    hits = {s["step"] for s in steps if "action cache" in s["why"]}
    if hits & STEPS != (STEPS if declared and not first else set()) or not STEPS <= {s["step"] for s in steps}:
        raise ValueError("unexpected action cache hits")
    return len(hits)


def table(rows):
    out = ["|Setting|First build (s)|Seconds|Median change in pairs|Restored steps|", "|---|---:|---|---:|---:|"]
    of = lambda name, first: [r for r in rows if r["setting"] == name and r["first"] == first]
    for name in SETTINGS:
        mine = of(name, False)
        change = "" if name == "baseline" else f"{median(100 * (a['seconds'] / b['seconds'] - 1) for a, b in zip(mine, of('baseline', False), strict=True)):+.1f}%"
        out.append(f"|{name}|{of(name, True)[0]['seconds']}|{' / '.join(str(r['seconds']) for r in mine)}|{change}|{mine[0]['restored']} of {len(mine[0]['steps'])}|")
    return "\n".join(out)


def main(shard):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise ValueError
    limits, rows, sizes = LIMITS[shard % 2], [], {}
    binaries, store = Path(os.environ["RUNNER_TEMP"]), Path(os.environ["TANDOOR_STORE"])
    with urlopen(JAR, timeout=60) as response:
        jar = response.read()
    if sha256(jar).hexdigest() != SUM:
        raise ValueError("unexpected checksum")
    with TemporaryDirectory() as temp:
        work = Path(temp).resolve()
        source, plain, root, reports = Path("source").resolve(), work / "source.tar", work / "app", work / "reports"
        env = driver.environment(work, {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME", "TANDOOR_CMDLINE_TOOLS")})
        # The project with the plugin is no longer the one that was compared with Gradle.
        env.update(TANDOOR_STORE=str(store), TANDOOR_CACHE="on", TANDOOR_STRICT_IMPORT="0", **limits)
        run(source, env, ["git", "archive", "-o", plain, "HEAD"], "archive")

        def fresh(archive, actions=None):
            for folder in (root, reports):
                shutil.rmtree(folder, ignore_errors=True)
                folder.mkdir()
            run(root, env, ["tar", "-xf", archive], "unpack")
            for part in store.iterdir() if store.is_dir() else []:
                if part.name != "files":
                    shutil.rmtree(part) if part.is_dir() else part.unlink()
            if actions:
                shutil.copytree(actions, store / "actions")
            subprocess.run(["sync"], check=True)

        def measure(name, first):
            engine, declared = SETTINGS[name]
            fresh(work / f"{name}.tar", None if first else work / f"{name}-actions")
            output, stats = invoke(root, env, [binaries / engine, "build", ":androidApp", "--variant", "debug", "--once", "--locked", "--steps", "--json",
                                               *([] if first else ["--offline"])], name)
            report = json.loads(output)
            if report.get("ok") is not True:
                raise ValueError
            rows.append(dict(setting=name, first=first, **stats, apk=sha256((root / report["apk"]).read_bytes()).hexdigest(),
                             reports=written(root, reports, declared), restored=restored(report["steps"], declared, first), steps=report["steps"]))
            print(name, "first" if first else "", rows[-1]["seconds"], "s", rows[-1]["restored"], "restored", flush=True)
            Path("metrics.json").write_text(json.dumps(dict(shard=shard, limits=limits, harness=os.environ["GITHUB_SHA"], sizes=sizes, samples=rows), indent=1))
            if any(rows[-1][k] != rows[0][k] for k in ("apk", "reports")):
                raise ValueError("outputs differ")

        for name, (engine, declared) in SETTINGS.items():
            fresh(plain)
            overlay(root, jar, reports, declared)
            run(root, env, [binaries / engine, "lock", ":androidApp", "--variant", "debug"], "lock")
            shutil.rmtree(root / ".tandoor", ignore_errors=True)
            run(root, env, ["tar", "-cf", work / f"{name}.tar", "."], "pack")
            measure(name, True)
            shutil.copytree(store / "actions", work / f"{name}-actions")
            sizes[name] = sum(p.stat().st_size for p in (store / "actions").rglob("*") if p.is_file())
        for i in range(ROUNDS):
            for name in order(list(SETTINGS), shard // 2 + i):
                measure(name, False)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(f"## Compiler plugin with restored actions, {limits}\n\n{table(rows)}\n\nActions in bytes: {sizes}", file=out)


if __name__ == "__main__":
    try:
        main(int(sys.argv[1]))
    except Exception as error:
        frame = error.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        sys.exit(f"Benchmark failed: {type(error).__name__}, line {frame.tb_lineno}")
