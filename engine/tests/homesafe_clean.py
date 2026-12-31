"""Clean HomeSafe debug builds of two engines on a hosted runner.

Usage: homesafe_clean.py SHARD. Every build starts from an empty output tree and a store
that holds only what was downloaded, as in a CI job that restores nothing else, so all
libraries are converted. `shared` also has the converted libraries of an earlier build in
its action cache, and none of its other actions. Next, each engine gets all actions that its
own first build left, as in a job that restores the outputs of main. Then both engines build the same small
edits in turn, each in a tree of its own. All APKs of the same sources must have the same bytes. Only
durations, step names of the published revision and hashes are kept.
"""
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
from statistics import median

import homesafe_benchmark as driver
from homesafe import run
from homesafe_bench import invoke, order

LIMITS = [dict(TANDOOR_THREADS="4", TANDOOR_HEAP="6g"), dict(TANDOOR_THREADS="2", TANDOOR_HEAP="3g")]
SETTINGS = {"baseline": ("baseline", False), "harness": ("harness", False), "shared": ("harness", True)}
LIBRARIES = {"librarydex", "synthetics", "desugaring"}
ROUNDS = 3


def keep_libraries(actions, to):
    """Copies the entries of converted libraries. The second line of a manifest starts with its kind and its blob."""
    count = 0
    for manifest in sorted((actions / "ac").glob("*/*")):
        kind, blob = manifest.read_bytes().split(b"\n", 2)[1].decode().split()[:2]
        if kind in LIBRARIES:
            for file in (manifest, actions / "cas" / blob[:2] / blob):
                copy = to / file.relative_to(actions)
                copy.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(file, copy)
            count += 1
    if not count:
        raise ValueError
    return count


def size(folder):
    """What the entries cost: bytes on disk, and packed as actions/cache does it."""
    pack = subprocess.Popen(["tar", "-cf", "-", "-C", folder, "."], stdout=subprocess.PIPE)
    packed = subprocess.run(["zstd", "-T0", "-q", "-c"], stdin=pack.stdout, stdout=subprocess.PIPE, check=True).stdout
    if pack.wait():
        raise ValueError
    return dict(bytes=sum(p.stat().st_size for p in folder.rglob("*") if p.is_file()), packed=len(packed))


def sample(done, busy, free):
    """CPU seconds and free memory of the whole machine, once a second."""
    def used():
        fields = [int(x) for x in Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]]
        return (sum(fields) - fields[3] - fields[4]) / os.sysconf("SC_CLK_TCK")
    start = used()
    while True:
        last = done.wait(1)
        busy[:] = [used() - start]
        free.append(next(int(l.split()[1]) >> 10 for l in Path("/proc/meminfo").read_text().splitlines() if l.startswith("MemAvailable:")))
        if last:
            return


def build(root, env, archive, store, binary, setting, *, actions=None, whole=False, first=False):
    shutil.rmtree(root, ignore_errors=True)
    root.mkdir()
    run(root, env, ["tar", "-xf", archive], "unpack")
    for part in store.iterdir() if store.is_dir() else []:
        if part.name != "files":
            shutil.rmtree(part) if part.is_dir() else part.unlink()
    if actions:
        shutil.copytree(actions, store / "actions")
    subprocess.run(["sync"], check=True)
    busy, free, done = [], [], Event()
    watch = Thread(target=sample, args=(done, busy, free), daemon=True)
    watch.start()
    try:
        args = [binary, "build", ":androidApp", "--variant", "debug", "--once", "--locked", "--steps", "--json", *([] if first else ["--offline"])]
        output, stats = invoke(root, env, args, setting)
    finally:
        done.set()
        watch.join()
    report = json.loads(output)
    apk = root / ".tandoor/debug/androidApp/androidApp-debug.apk"
    if report.get("ok") is not True or root / report["apk"] != apk:
        raise ValueError
    steps = report["steps"]
    restored = sum("action cache" in s["why"] for s in steps)
    # A setting that restored nothing, or more than it was meant to, would measure something else.
    if bool(actions) != bool(restored) or not whole and any(s["step"].startswith(":") and not s["step"].endswith(" fixed dex") for s in steps if "action cache" in s["why"]):
        raise ValueError
    return dict(setting=setting, **stats, apk=sha256(apk.read_bytes()).hexdigest(), cpu_seconds=round(busy[0], 1),
                least_free_mib=min(free), restored=restored, steps=steps)


def small(work, env, archive, store, binaries, shard):
    """Builds after no change and after edits, in one tree for each engine. The last APKs equal a clean build's."""
    names, rows, roots = ["baseline", "harness"], [], {n: work / n / "app" for n in ("baseline", "harness", "clean")}
    flags = ["build", ":androidApp", "--variant", "debug", "--once", "--locked", "--offline", "--json"]

    def once(name, phase, binary=None):
        output, stats = invoke(roots[name], env, [binaries / (binary or name), *flags], name)
        apk = roots[name] / ".tandoor/debug/androidApp/androidApp-debug.apk"
        if json.loads(output).get("ok") is not True:
            raise ValueError
        return dict(setting=name, phase=phase, **stats, apk=sha256(apk.read_bytes()).hexdigest())

    def edit(name, module, i):
        file = roots[name] / module / "src/commonMain/kotlin/BenchProbe.kt"
        file.write_text(f"package benchmark.{Path(module).name.replace('-', '')}\n\nfun probe(x: Int): Int = x + {i}\n")
    for root in roots.values():
        root.mkdir(parents=True)
        run(root, env, ["tar", "-xf", archive], "unpack")
    for name in names:
        once(name, "first")
    for i in range(5):
        for phase, module in (("unchanged", None), ("feature", "features/fitness"), ("core", "core-model")):
            pair = []
            for name in order(names, shard + i):
                if module:
                    edit(name, module, i)
                pair.append(once(name, phase))
            if pair[0]["apk"] != pair[1]["apk"]:
                raise ValueError("APK bytes differ")
            rows += pair
    for module in ("features/fitness", "core-model"):
        edit("clean", module, 4)
    # Nothing of the edits' own compilations may be restored here.
    shutil.rmtree(store / "actions", ignore_errors=True)
    if once("clean", "clean", "harness")["apk"] != rows[-1]["apk"]:
        raise ValueError("APK bytes differ")
    return rows


def small_table(rows):
    out = ["|Build|Baseline (s)|Harness (s)|Median change in pairs|", "|---|---|---|---:|"]
    for phase in dict.fromkeys(r["phase"] for r in rows):
        a, b = ([r["seconds"] for r in rows if (r["phase"], r["setting"]) == (phase, name)] for name in ("baseline", "harness"))
        change = median(100 * (y / x - 1) for x, y in zip(a, b, strict=True))
        out.append(f"|{phase}|{' / '.join(map(str, a))}|{' / '.join(map(str, b))}|{change:+.1f}%|")
    return "\n".join(out)


def restored_table(rows):
    a, b = ([r for r in rows if r["setting"] == name] for name in ("baseline", "harness"))
    change = median(100 * (y["seconds"] / x["seconds"] - 1) for x, y in zip(a, b, strict=True))
    lines = [f"|{name}|{' / '.join(str(r['seconds']) for r in l)}|{end}|{l[0]['restored']} of {len(l[0]['steps'])}|" for name, l, end in (("Baseline", a, ""), ("Harness", b, f"{change:+.1f}%"))]
    return "\n".join(["|All actions restored|Seconds|Median change in pairs|Restored steps|", "|---|---|---:|---:|", *lines])


def table(rows):
    out = ["|Setting|Seconds|Median change in pairs|CPU s|Peak MiB|MiB left|", "|---|---|---:|---|---:|---:|"]
    base = [r for r in rows if r["setting"] == "baseline"]
    for name in ["downloads", *SETTINGS]:
        mine = [r for r in rows if r["setting"] == name]
        change = "" if name in ("downloads", "baseline") else f"{median(100 * (a['seconds'] / b['seconds'] - 1) for a, b in zip(mine, base, strict=True)):+.1f}%"
        out.append(f"|{name}|{' / '.join(str(r['seconds']) for r in mine)}|{change}|{' / '.join(str(r['cpu_seconds']) for r in mine)}|"
                   f"{max(r['peak_kib'] for r in mine) >> 10}|{min(r['least_free_mib'] for r in mine)}|")
    return "\n".join(out)


def main(shard):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise ValueError
    limits, rows, edits, whole, sizes = LIMITS[shard % 2], [], [], [], {}
    binaries, store = Path(os.environ["RUNNER_TEMP"]), Path(os.environ["TANDOOR_STORE"])
    cores = len({p.read_text() for p in Path("/sys/devices/system/cpu").glob("cpu[0-9]*/topology/thread_siblings_list")})
    cpu = next((l.split(":")[1].strip() for l in Path("/proc/cpuinfo").read_text().splitlines() if l.startswith("model name")), "")
    with TemporaryDirectory() as temp:
        work = Path(temp).resolve()
        source, archive, root, libraries = Path("source").resolve(), work / "source.tar", work / "app", work / "libraries"
        env = driver.environment(work, {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME", "TANDOOR_CMDLINE_TOOLS")})
        env.update(TANDOOR_STORE=str(store), TANDOOR_CACHE="on", TANDOOR_STRICT_IMPORT="1", **limits)
        run(source, env, ["git", "archive", "-o", archive, "HEAD"], "archive")
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()

        def save():
            """After every build, so that a later failure does not lose what was measured."""
            Path("metrics.json").write_text(json.dumps(dict(source=head, shard=shard, limits=limits, cpu=cpu, cpu_count=os.cpu_count(), cores=cores,
                                                            harness=os.environ["GITHUB_SHA"], samples=rows, restored=whole, edits=edits, sizes=sizes), indent=1))

        def measure(setting, binary, to=rows, **more):
            to.append(build(root, env, archive, store, binaries / binary, setting, **more))
            row = to[-1]
            save()
            if row["apk"] != rows[0]["apk"]:
                raise ValueError("APK bytes differ")
            print(setting, row["seconds"], "s", row["cpu_seconds"], "CPU s", row["restored"], "restored", flush=True)
        measure("downloads", "harness", first=True)
        sizes.update(all=size(store / "actions"), entries=keep_libraries(store / "actions", libraries), libraries=size(libraries))
        print(sizes, flush=True)
        shutil.copytree(store / "actions", work / "harness-actions")
        for i in range(ROUNDS):
            for name in order(list(SETTINGS), shard // 2 + i):
                binary, shared = SETTINGS[name]
                measure(name, binary, actions=libraries if shared else None)
                if name == "baseline" and i == 0:
                    shutil.copytree(store / "actions", work / "baseline-actions")
                    sizes["baseline"] = size(store / "actions")
        for i in range(ROUNDS):
            for name in order(["baseline", "harness"], shard // 2 + i):
                measure(name, name, whole, actions=work / f"{name}-actions", whole=True)
        edits += small(work, env, archive, store, binaries, shard)
        save()
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(f"## Clean debug, {limits}, {cores} cores, {cpu}\n\n{table(rows)}\n\n{restored_table(whole)}\n\n{small_table(edits)}\n\nAction cache in bytes: {sizes}", file=out)


if __name__ == "__main__":
    try:
        main(int(sys.argv[1]))
    except Exception as error:
        frame = error.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        sys.exit(f"Benchmark failed: {type(error).__name__}, line {frame.tb_lineno}: {error if type(error).__name__ == 'Blocked' else ''}")
