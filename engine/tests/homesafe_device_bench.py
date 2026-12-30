"""Hosted HomeSafe instrumentation assembly. Keep only timings and APK hashes."""
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

from homesafe import Blocked, run
from homesafe_benchmark import KEY, KEY_SHA, environment
from homesafe_bench import order
from homesafe_tune import timed

MODULES = "core-model core-data shared app androidApp atlas car3d finance fitness home packages weather".split()
DEVICE = ["device-test", *(":" + m for m in MODULES), "--variant", "debug", "--assemble-only", "--locked", "--json"]


def probe(repo):
    # Read the scheduler's existing measurements after it joins all workers.
    # Instrument both binaries identically, without changing the CLI or its JSON.
    path = repo / "engine/crates/tandoor/src/sched.rs"
    marker = "let s = state.into_inner().unwrap();"
    code = r"""
    if let Some(path) = std::env::var_os("TD_BENCH_TRACE") {
        use std::io::Write;
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let offset = t0.duration_since(*START.get_or_init(|| t0));
        let mut out = std::io::BufWriter::new(std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap());
        for r in &s.ran {
            writeln!(out, "{} {} {}", (offset+r.start).as_micros(), r.took.as_micros(), steps[r.step].name).unwrap();
        }
    }
"""
    src = path.read_text()
    if src.count(marker) != 1:
        raise ValueError
    path.write_text(src.replace(marker, marker + code))


def timeline(path):
    rows = []
    for line in path.read_text().splitlines():
        start, duration, module, kind = line.split(" ", 3)
        if module.endswith("@androidTest") and kind in ("kotlin", "javac", "link", "dex", "R dex", "apk"):
            index = MODULES.index(module[1:-len("@androidTest")])
            rows.append([index, kind, int(start), int(duration)])
    if sum(kind == "apk" for _, kind, *_ in rows) != len(MODULES):
        raise ValueError
    return sorted(rows, key=lambda r: r[2])


def hashes(root, output):
    reports = json.loads(output)
    digests = []
    for module, report in zip(MODULES, reports, strict=True):
        if report["ok"] is not True or module + "@androidTest" not in Path(report["testApk"]).parts:
            raise ValueError
        if module == "androidApp":
            if not report["orchestrator"] or len(report["helperApks"]) != 2:
                raise ValueError
            digests.append(sha256((root / report["apk"]).read_bytes()).hexdigest())
        digests.append(sha256((root / report["testApk"]).read_bytes()).hexdigest())
    return digests


def settings(shard):
    return [name for pair in range(2) for name in order(["baseline", "harness"], pair + shard)]


def measure(work, shard):
    env = environment(work, {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME", "TANDOOR_CMDLINE_TOOLS")})
    env.update(TANDOOR_STORE=os.environ["TANDOOR_STORE"], TANDOOR_CACHE="off", TANDOOR_STRICT_IMPORT="1",
               TANDOOR_THREADS="4", TANDOOR_HEAP="6g")
    root, trace = work / "app", work / "trace"
    root.mkdir()
    archive = work / "source.tar"
    run(Path("source"), env, ["git", "archive", "-o", archive, "HEAD"], "archive")
    run(root, env, ["tar", "-xf", archive], "unpack")
    binaries = Path(os.environ["RUNNER_TEMP"])
    # Libraries otherwise generate a fresh debug identity on each runner.
    key = (root / KEY).read_bytes()
    if sha256(key).hexdigest() != KEY_SHA:
        raise ValueError
    prefs = work / "android"
    prefs.mkdir()
    (prefs / "debug.keystore").write_bytes(key)
    env["ANDROID_USER_HOME"] = str(prefs)
    lock = (root / "tandoor.lock").read_bytes()
    print("Preparing locked dependencies")
    reference = hashes(root, run(root, env, [binaries / "baseline", *DEVICE], "prepare"))
    rows = []
    for name in settings(shard):
        shutil.rmtree(root / ".tandoor")
        binary = binaries / name
        if shard >= 2:
            print("Building app", name)
            run(root, env, [binary, "build", ":androidApp", "--variant", "debug", "--once",
                            "--locked", "--offline", "--json"], "app")
        for phase in (["after-app"] if shard >= 2 else ["cold", "unchanged"]):
            trace.unlink(missing_ok=True)
            output, stats, low = timed(root, dict(env, TD_BENCH_TRACE=str(trace)),
                                       [binary, *DEVICE, "--offline"], phase)
            if hashes(root, output) != reference or (root / "tandoor.lock").read_bytes() != lock:
                raise ValueError("APK or lock changed")
            rows.append(dict(setting=name, phase=phase, timeline=timeline(trace), **stats, least_available_mib=low))
            print(name, phase, stats, low, "MiB left")
    return dict(apk_sha256=reference, samples=rows)


def main(shard):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise ValueError
    with TemporaryDirectory() as temp:
        metrics = measure(Path(temp).resolve(), shard)
    metrics["baseline"] = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd="baseline", text=True).strip()
    metrics.update(source=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd="source", text=True).strip(),
                   harness=os.environ["GITHUB_SHA"], shard=shard, cpu_count=os.cpu_count())
    Path("metrics.json").write_text(json.dumps(metrics, indent=2))


if __name__ == "__main__":
    try:
        if sys.argv[1] == "probe":
            probe(Path(sys.argv[2]))
        else:
            main(int(sys.argv[1]))
    except Exception as error:
        sys.exit(f"Device benchmark failed: {type(error).__name__} {error if isinstance(error, Blocked) else ''}")
