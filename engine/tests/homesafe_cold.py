"""Hosted clean optimized builds. Only fixed labels, hashes and metrics leave the runner."""
from hashlib import sha256
import json
import os
from pathlib import Path
import secrets
import shutil
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread

from homesafe import run
from homesafe_benchmark import environment, prepare_locked, VARIANT
from homesafe_edits import outputs
from homesafe_bench import add_probe
from homesafe_tune import paired_changes, pairs, timed

REVISION = "915a19c197659afcdc3ea7a8fa997384a8fb5baa"
PACKAGE = "com.meticulouscreations.homesafe"
KEY = ("ANDROID_KEYSTORE_FILE", "ANDROID_KEYSTORE_PASSWORD", "ANDROID_KEY_ALIAS", "ANDROID_KEY_PASSWORD")


def services():
    return json.dumps({"project_info": {"project_number": "123456789", "project_id": "synthetic"}, "client": [
        {"client_info": {"mobilesdk_app_id": f"1:123456789:android:{name}", "android_client_info": {"package_name": package}},
         "api_key": [{"current_key": f"synthetic-{name}"}]}
        for name, package in (("debug", PACKAGE + ".debug"), ("release", PACKAGE))]})


def bundle_environment(work, env):
    # One ephemeral RSA key per runner. Compare signed bundles within a runner.
    password, store = secrets.token_hex(16), work / "throwaway.p12"
    keyed = dict(env, **dict(zip(KEY, (str(store), password, "temp", password))))
    run(work, keyed, ["keytool", "-genkeypair", "-keystore", store, "-storepass:env", KEY[1], "-alias", "temp",
                      "-storetype", "PKCS12", "-keyalg", "RSA", "-keysize", "2048", "-dname", "CN=Release check",
                      "-validity", "10000"], "throwaway key")
    return keyed


def hashes(root, output, bundle):
    if not bundle:
        return outputs(root, output)
    report = json.loads(output)
    path = root / ".tandoor/release/androidApp/androidApp-release.aab"
    if report.get("ok") is not True or report.get("signed") is not True or root / report["bundle"] != path:
        raise ValueError
    return {"aab": sha256(path.read_bytes()).hexdigest(),
            "mapping": sha256((path.parent / "mapping.txt").read_bytes()).hexdigest()}


def phases(report):
    steps = report["steps"]
    shrink, = [step for step in steps if step["step"].partition(" ")[2] == "shrink"]
    start, took = shrink["start"], shrink["seconds"]
    end = max(step["start"] + step["seconds"] for step in steps)
    if not 0 < start < start + took < end:
        raise ValueError
    return dict(before=round(start, 3), shrink=round(took, 3), after=round(end - start - took, 3))


def measure(work, variant, shard):
    source = Path("source").resolve()
    binaries = Path(os.environ["RUNNER_TEMP"])
    env = environment(work, {k: os.environ[k] for k in ("PATH", "JAVA_HOME", "ANDROID_HOME", "TANDOOR_CMDLINE_TOOLS")})
    env.update(TANDOOR_THREADS="4", TANDOOR_HEAP="6g")
    if run(source, env, ["git", "rev-parse", "HEAD"], "revision").decode().strip() != REVISION:
        raise ValueError
    archive, root = work / "source.tar", work / "app"
    run(source, env, ["git", "archive", "-o", archive, REVISION], "archive")
    args = ["build", ":androidApp", "--variant", variant, "--once", "--locked", "--json"]
    bundle = variant == "release"
    if bundle:
        args.append("--bundle")
        env = bundle_environment(work, env)
    rows, loads = [], {}
    for index, name in enumerate(["baseline", "harness", *pairs(shard)], -1):
        if root.exists():
            shutil.rmtree(root)
        root.mkdir()
        run(root, env, ["tar", "-xf", archive], "unpack")
        if bundle:
            (root / "androidApp/google-services.json").write_text(services())
        else:
            prepare_locked(root)
        lock = (root / "tandoor.lock").read_bytes()
        print("Building", name, flush=True)
        if index <= 0:
            # Build each version of the Java worker outside the timer. Count
            # compiler definitions only on these unmeasured runs.
            opts = f"-Xlog:class+load=info:file={work}/{name}-%p.log"
            flags = ["--offline"] if index == 0 else []
            output = run(root, dict(env, TANDOOR_JAVA_OPTIONS=opts), [binaries / name, *args, *flags], "prepare")
            loads[name] = sum(path.read_bytes().count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:")
                              for path in work.glob(f"{name}-*.log"))
            if index < 0:
                reference = hashes(root, output, bundle)
            elif reference != hashes(root, output, bundle):
                raise ValueError
            # Exercise the transition back to a short-lived C1 compiler.
            # Use the same kept class for the app in both release variants.
            add_probe(root, VARIANT)
            edited = run(root, env, [binaries / name, *args, "--offline"], "edit")
            digest = hashes(root, edited, bundle)
            if index < 0:
                edit_reference = digest
            elif digest != edit_reference or digest == reference:
                raise ValueError
        else:
            # Record only which compiler policy ran, never the command line.
            policies, done = set(), Event()

            def sample():
                while not done.wait(0.5):
                    try:
                        pid = int((root / ".tandoor" / variant / "worker.pid").read_text())
                        args = (Path("/proc") / str(pid) / "cmdline").read_bytes().split(b"\0")
                    except (OSError, ValueError):
                        continue
                    if b"-XX:FreqInlineSize=40" in args:
                        policies.add("tiered40")
                    if b"-XX:TieredStopAtLevel=1" in args:
                        policies.add("c1")
                    if b"-XX:FreqInlineSize=100" in args:
                        return

            thread = Thread(target=sample, daemon=True)
            thread.start()
            try:
                output, stats, low = timed(root, env, [binaries / name, *args, "--offline"], name)
            finally:
                done.set()
                thread.join()
            stats["compiler"] = sorted(policies)
            if hashes(root, output, bundle) != reference:
                raise ValueError
            steps = phases(json.loads(output))
            rows.append(dict(setting=name, pair=(index + 1) // 2, steps=steps, least_available_mib=low, **stats))
            print(stats["seconds"], "s,", steps, "s,", low, "MiB left", flush=True)
        if (root / "tandoor.lock").read_bytes() != lock:
            raise ValueError
    return rows, dict(clean=reference, edit=edit_reference), loads


def main(variant, shard):
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or variant not in (VARIANT, "release"):
        raise ValueError
    with TemporaryDirectory() as tmp:
        samples, reference, loads = measure(Path(tmp).resolve(), variant, shard)
    base = run(Path("baseline"), os.environ, ["git", "rev-parse", "HEAD"], "baseline").decode().strip()
    changes = paired_changes(samples)
    metrics = dict(source=REVISION, harness=os.environ["GITHUB_SHA"], baseline=base, shard=shard, variant=variant,
                   cpu_count=os.cpu_count(), samples=samples, changes=changes, compiler_loads=loads, sha256=reference)
    Path("metrics.json").write_text(json.dumps(metrics, indent=2))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(f"## Clean {variant}, runner {shard}, identical outputs\n", file=out)
        print("|Pair|Wall change|Shrink change|\n|---:|---:|---:|", file=out)
        for i, row in enumerate(changes, 1):
            print(f"|{i}|{row['wall_pct']:+.1f}%|{row['shrink_pct']:+.1f}%|", file=out)


if __name__ == "__main__":
    try:
        main(sys.argv[1], int(sys.argv[2]))
    except Exception as error:
        sys.exit(f"Clean optimized comparison failed ({type(error).__name__})")
