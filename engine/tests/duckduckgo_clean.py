"""Two cold playDebug pairs on one provisioned GitHub runner. Only downloads survive."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from threading import Event
import time

import ci_apps as ci
import duckduckgo_build as ddg
from duckduckgo_profile import apk_layout, peak_rss, require_same_apk

APP = ci.APPS["duckduckgo"]
JVM = "-Xmx6g -XX:+UseParallelGC -XX:ReservedCodeCacheSize=512m -Dfile.encoding=UTF-8"
SETTINGS = {"tiered": JVM, "C1": JVM + " -XX:TieredStopAtLevel=1"}
PAIRS = (("gradle", "tandoor"), ("tandoor", "gradle"))


def command(tool, setting, offline):
    flags = ["--offline"] if offline else []
    if tool == "gradle":
        return ["./gradlew", ":app:assemblePlayDebug", "--no-daemon", "--parallel",
                "--configuration-cache", "--no-build-cache", "--max-workers=4",
                "--no-scan", "--console=plain", "-Dpts.enabled=false",
                "-Pkotlin.compiler.execution.strategy=in-process",
                "-Dorg.gradle.jvmargs=" + SETTINGS[setting], *flags]
    return ["tandoor", "build", APP.module, "--variant", APP.variant,
            "--locked", "--once", "--steps", "--json", *flags]


@contextmanager
def cold_state(root, downloads):
    """Expose only downloads, at fixed paths. Tandoor also reads Gradle's downloaded JARs."""
    state = root / "state"
    state.mkdir()
    gradle, store = state / "gradle", state / "store"
    moved = []
    try:
        for source, target, name in [(downloads["gradle"], gradle, "wrapper/dists"),
                                     (downloads["gradle"], gradle, "caches/modules-2"),
                                     (downloads["tandoor"], store, "files")]:
            (target / name).parent.mkdir(exist_ok=True, parents=True)
            if name == "files" and not (source / name).exists():
                continue
            (source / name).rename(target / name)
            moved.append((source / name, target / name))
        yield dict(os.environ, GRADLE_USER_HOME=str(gradle), TANDOOR_STORE=str(store))
    finally:
        for original, live in moved:
            live.rename(original)
        shutil.rmtree(state)


def cpu_seconds():
    # The runner is dedicated to this job. Exclude idle and IO wait.
    ticks = [int(n) for n in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]
    return (sum(ticks) - ticks[3] - ticks[4]) / os.sysconf("SC_CLK_TCK")


def build(project, env, args):
    done = Event()
    with ThreadPoolExecutor(max_workers=1) as pool:
        cpu = cpu_seconds()
        start = time.monotonic()
        with subprocess.Popen(args, cwd=project, env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True) as process:
            peak = pool.submit(peak_rss, process.pid, done)
            try:
                stdout, stderr = process.communicate()
            finally:
                elapsed = time.monotonic() - start
                busy = cpu_seconds() - cpu
                done.set()
    if process.returncode:
        print(stdout[-3000:], stderr[-3000:])
        raise subprocess.CalledProcessError(process.returncode, args)
    return stdout, dict(build=elapsed, cpu_seconds=busy, peak_rss_kib=peak.result())


def output(project, tool, stdout, store, *, restored_dex=None):
    if tool == "gradle":
        if " FROM-CACHE" in stdout or "Configuration cache entry reused" in stdout or "Reusing configuration cache" in stdout:
            raise ValueError("Gradle reused compiled outputs or configuration")
        apk, = (project / "app/build/outputs/apk").rglob("*.apk")
        return apk, dict(tasks=stdout.count("> Task "))
    data = json.loads(stdout)
    apk = (project / data["apk"]).resolve(strict=True)
    steps = data["steps"]
    if data["settings"]["threads"] != 4 or data["settings"]["heap"] != "6g":
        raise ValueError("Unexpected Tandoor settings")
    if not data["ok"] or not data["signed"] or not apk.is_relative_to(project):
        raise ValueError("Expected a signed APK in this checkout")
    if not any(s["step"] == ":app apk" for s in steps) or any(
            "restored" in s["why"] or "from local seed" in s["why"] for s in steps):
        raise ValueError("Expected a cold assembly")
    keys = set(data["libraryDexKeys"])
    if not keys or keys != ddg.dex_keys(store):
        raise ValueError("Inconsistent external DEX keys")
    if restored_dex is None:
        if len(keys) != ddg.conversions(data):
            raise ValueError("Expected all external DEX conversions from scratch")
    elif keys != restored_dex or ddg.conversions(data):
        raise ValueError("Expected all external DEX conversions from the dependency cache")
    if not isinstance(data.get("warnings"), list):
        raise ValueError("Expected the complete compiler diagnostics")
    warnings = sorted(json.dumps(w, sort_keys=True).replace(str(project), "<project>").replace(str(store), "<store>")
                      for w in data["warnings"])
    return apk, dict(external_dex=len(keys), settings=data["settings"], warning_count=len(warnings),
                     warning_digest=hashlib.sha256(json.dumps(warnings).encode()).hexdigest(),
                     steps=[[s["step"], s["start"], s["seconds"]] for s in steps])


def sample(root, template, tool, phase, pair, setting, env):
    project = root / "checkout"
    args = command(tool, setting, phase != "prime")
    print(phase, pair, args, flush=True)
    if phase != "prime":
        subprocess.run(["sudo", "sh", "-c", "sync; echo 3 > /proc/sys/vm/drop_caches"], check=True)
    start = time.monotonic()
    shutil.copytree(template, project, symlinks=True)
    ready = time.monotonic()
    stdout, stats = build(project, env, args)
    apk, details = output(project, tool, stdout, Path(env["TANDOOR_STORE"]))
    identity = ci.verify(apk, APP, "")
    staged = root / (tool + ".apk")
    shutil.copyfile(apk, staged)
    digest = ci.sha(staged)
    end = time.monotonic()
    row = dict(tool=tool, phase=phase, pair=pair, command=args, identity=identity, sha256=digest,
               checkout=ready-start, seconds=end-start, verify_stage=end-ready-stats["build"], **stats, **details)
    print(json.dumps({k: v for k, v in row.items() if k != "steps"}), flush=True)
    if tool == "tandoor":
        print("Longest steps (start, duration)", sorted(details["steps"], key=lambda s: -s[2])[:10], flush=True)
    if tool == "tandoor" and (project / "tandoor.lock").read_bytes() != (template / "tandoor.lock").read_bytes():
        raise ValueError("Build changed the lock")
    shutil.rmtree(project)
    return row


def summarize(result, reference, fields):
    # Preserve raw timing evidence, even when it cannot establish a win.
    rows = result["runs"]
    diagnostics = [f"pair {r['pair']} had {r['warning_count']} warnings, clean had {reference['warning_count']}"
                   for r in rows if r["tool"] == "tandoor" and r["phase"] == "measure"
                   and r["warning_digest"] != reference["warning_digest"]]
    differences = sorted({d for c in result["comparisons"] for d in c["differences"]})
    result.update(diagnostic_mismatches=diagnostics, differences=differences,
                  verified=not diagnostics and not differences)
    for field in fields:
        stats = ci.summarize([dict(r, seconds=r[field]) for r in rows])
        stats["target_met"] &= result["verified"]
        result[field] = stats
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        for reason in differences + diagnostics:
            print(f"\n**Unverified comparison** — {reason}", file=out)
    if diagnostics:
        raise ValueError("Diagnostics differ from clean build: " + ", ".join(diagnostics))


def benchmark(root, source, report):
    original = root / "original"
    ddg.checkout(source, original)
    templates = {"gradle": original}
    downloads = {"gradle": Path(os.environ["GRADLE_USER_HOME"]), "tandoor": Path(os.environ["TANDOOR_STORE"])}
    rows, comparisons = [], []
    reference = None

    def run(tool, phase, pair=0, setting=None):
        nonlocal reference
        if phase == "prime":
            row = sample(root, templates[tool], tool, phase, pair, setting, os.environ)
        else:
            with cold_state(root, downloads) as env:
                row = sample(root, templates[tool], tool, phase, pair, setting, env)
        rows.append(row)
        if tool == "tandoor":
            current = dict(label=f"{phase} {pair}", sha256=row["sha256"],
                           _steps=[s[0] for s in row["steps"]], _layout=apk_layout(root / "tandoor.apk"))
            if reference is None:
                reference = current
            else:
                require_same_apk(reference, current)
        return row

    def check():
        if rows[-1]["identity"] != rows[-2]["identity"]:
            raise ValueError("APK identities differ")
        for tool in PAIRS[0]:
            ddg.verify_apk(root / (tool + ".apk"), {})
        comparisons.append(ci.compare("duckduckgo", root / "gradle.apk", root / "tandoor.apk"))

    result = dict(revision=APP.revision, variant=APP.variant, tandoor_commit=os.environ["GITHUB_SHA"],
                  tandoor_sha256=ci.sha(Path(shutil.which("tandoor"))), image=os.getenv("ImageVersion"),
                  java=os.environ["JAVA_HOME"], runs=rows, comparisons=comparisons)
    try:
        run("gradle", "prime", setting="tiered")
        templates["tandoor"] = ci.prepare("duckduckgo", source, root, report.parent, original)
        result["lock_sha256"] = ci.sha(templates["tandoor"] / "tandoor.lock")
        run("tandoor", "prime")
        check()
        trials = {s: run("gradle", "tune", setting=s)["build"] for s in SETTINGS}
        chosen = result["chosen"] = min(trials, key=trials.get)
        for pair, order in enumerate(PAIRS, 1):
            for tool in order:
                run(tool, "measure", pair, chosen if tool == "gradle" else None)
            check()
        summarize(result, next(r for r in rows if r["tool"] == "tandoor"), ("build", "seconds"))
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            print("### DuckDuckGo playDebug · downloads only · two alternating pairs\n", file=summary)
            for key, label in [("build", "Build"), ("seconds", "Checkout through verified, staged APK")]:
                stats = result[key]
                print(f"* {label} — Gradle ({chosen}) {stats['median_seconds']['gradle']:.2f}s, "
                      f"Tandoor {stats['median_seconds']['tandoor']:.2f}s, "
                      f"{stats['saved_percent']:.1f}% saved, 75% target met **{stats['target_met']}**", file=summary)
    finally:
        report.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or not __debug__:
        raise SystemExit("Use a dedicated GitHub-hosted runner with Python assertions enabled")
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as tmp:
        root = Path(tmp)
        os.environ.update(CI="true", TANDOOR_CACHE="off", TANDOOR_HEAP="6g", TANDOOR_THREADS="4")
        for name in ("TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
            os.environ.pop(name, None)
        benchmark(root, Path("upstream").resolve(), Path("ddg-clean.json"))
