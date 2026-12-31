"""Compare the threads and heap that Tandoor chooses by itself with the ones tuned by hand, on one hosted runner.

Every run is a clean, offline build of the same published revision, in alternating pairs, and all APKs must have the same
bytes. Shard 3 builds in a systemd scope with two CPUs and 7 GB, the size of a small runner or container, without swap.
Only settings, step kinds, durations and hashes leave the runner.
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

import homesafe_benchmark as driver
from homesafe import run
from homesafe_bench import order
from homesafe_tune import kinds, timed

SMALL = 3
# What was set by hand, and what Tandoor must choose when nothing is set.
MANUAL = {False: ("4", "6g"), True: ("2", "3g")}
SCOPE = ["MemoryMax=7G", "MemorySwapMax=0", "CPUQuota=200%"]
# The scope is gone when its command ends, so the command itself notes what the kernel counted.
COUNT = ('"$@"; code=$?; at=/sys/fs/cgroup$(sed -n "s/^0:://p" /proc/self/cgroup); '
         'cat "$at/memory.events" > "$SCOPE_EVENTS"; exit $code')


def runs(shard):
    """Three pairs, or two where every build takes twice as long. The first build alternates, also between shards."""
    return [name for i in range(2 if shard == SMALL else 3) for name in order(["manual", "unset"], shard + i)]


def scoped(command, env, events, *, scope=SCOPE):
    """sudo starts the scope and drops the environment, so env passes it on."""
    return ["sudo", "systemd-run", "--scope", "--quiet", f"--uid={os.getuid()}", f"--gid={os.getgid()}",
            *(x for p in scope for x in ("-p", p)), "env", "-i", *(f"{k}={v}" for k, v in env.items()),
            f"SCOPE_EVENTS={events}", "sh", "-c", COUNT, "sh", *map(str, command)]


def killed(events):
    return int(dict(line.split() for line in events.splitlines())["oom_kill"])


def check_settings(settings, name, small):
    """A comparison of a build with itself would prove nothing."""
    threads, heap = MANUAL[small]
    chosen = (str(settings["threads"]), settings["heap"], settings["threadsFrom"], settings["heapFrom"])
    source = ("TANDOOR_THREADS", "TANDOOR_HEAP") if name == "manual" else ("machine", "machine")
    if chosen != (threads, heap, *source):
        raise ValueError(f"unexpected settings {settings}")


def changes(rows):
    result = []
    for i in range(0, len(rows), 2):
        pair = {r["setting"]: r for r in rows[i:i + 2]}
        result.append(round(100 * (pair["unset"]["seconds"] / pair["manual"]["seconds"] - 1), 1))
    return result


def measure(variant, shard, work):
    source, small = Path("source").resolve(), shard == SMALL
    env = driver.environment(work, {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME", "TANDOOR_CMDLINE_TOOLS")})
    env.update(TANDOOR_STORE=os.environ["TANDOOR_STORE"], TANDOOR_CACHE="off", TANDOOR_STRICT_IMPORT="1")
    unset = {k: v for k, v in env.items() if k not in ("TANDOOR_THREADS", "TANDOOR_HEAP")}
    manual = dict(unset, **dict(zip(("TANDOOR_THREADS", "TANDOOR_HEAP"), MANUAL[small])))
    archive, root, events = work / "source.tar", work / "app", work / "events"
    run(source, env, ["git", "archive", "-o", archive, "HEAD"], "archive")
    command = [Path(os.environ["RUNNER_TEMP"]) / "harness", "build", ":androidApp", "--variant", variant, "--once", "--locked", "--json"]
    rows, reference = [], None
    for name in ["prepare", *runs(shard)]:
        shutil.rmtree(root, ignore_errors=True)
        root.mkdir()
        run(root, env, ["tar", "-xf", archive], "unpack")
        if variant == driver.VARIANT:
            driver.prepare_locked(root)
        print("Building", name, flush=True)
        used = unset if name == "unset" else manual
        # Only the timed builds are small. Preparation downloads the libraries.
        limited = small and name != "prepare"
        words = command if name == "prepare" else [*command, "--offline"]
        output, stats, low = timed(root, used, scoped(words, used, events) if limited else words, name)
        report = json.loads(output)
        apk = root / f".tandoor/{variant}/androidApp/androidApp-{variant}.apk"
        if report.get("ok") is not True or report.get("signed") is not True or root / report["apk"] != apk:
            raise ValueError
        if limited:
            stats["oom_kills"] = killed(events.read_text())
            if stats["oom_kills"] or report["settings"]["memoryMiB"] != 7 * 1024 or report["settings"]["cpus"] != 2:
                raise ValueError(f"the limits of the scope do not show: {report['settings']}")
        if name != "prepare":
            check_settings(report["settings"], name, small)
        digest = sha256(apk.read_bytes()).hexdigest()
        reference = reference or digest
        if digest != reference:
            raise ValueError("APK bytes differ between settings")
        rows.append(dict(setting=name, **stats, least_available_mib=low, settings=report["settings"], steps=kinds(report)))
        print(name, stats["seconds"], "s", stats["peak_kib"], "KiB peak", low, "MiB left", report["settings"], flush=True)
    return rows, reference


def main(variant, shard):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or variant not in ("debug", driver.VARIANT):
        raise ValueError
    with TemporaryDirectory() as temp:
        rows, digest = measure(variant, shard, Path(temp).resolve())
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd="source", text=True).strip()
    pairs = changes(rows[1:])
    Path("metrics.json").write_text(json.dumps(dict(
        source=head, harness=os.environ["GITHUB_SHA"], variant=variant, shard=shard, samples=rows, pairs=pairs, apk_sha256=digest), indent=2))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        where = "2 CPUs and 7 GB" if shard == SMALL else "the whole runner"
        print(f"## Clean {variant} on {where}, shard {shard}, identical APKs", file=out)
        print(f"Unset against set by hand, pair by pair: {', '.join(f'{p:+}%' for p in pairs)}. Median {median(pairs):+.1f}%.\n", file=out)
        print("|Setting|Threads|Heap|Seconds|Peak RSS MiB|MiB left|\n|---|---:|---:|---:|---:|---:|", file=out)
        for r in rows[1:]:
            print(f"|{r['setting']}|{r['settings']['threads']}|{r['settings']['heap']}|{r['seconds']}|{r['peak_kib'] / 1024:.0f}|{r['least_available_mib']}|", file=out)


if __name__ == "__main__":
    try:
        main(sys.argv[1], int(sys.argv[2]))
    except Exception as error:
        # Blocked holds a fixed stage name and exit code, and ValueError only what is checked above. Never tool output.
        sys.exit(f"Comparison failed: {type(error).__name__}: {error if type(error) is ValueError or type(error).__name__ == 'Blocked' else ''}")
