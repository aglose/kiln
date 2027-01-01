"""Run the two fresh-source playDebug edits with strict decoded and clean controls."""
from collections import Counter
from contextlib import contextmanager
from difflib import unified_diff
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import time

import ci_apps as ci
import duckduckgo_build as ddg
import duckduckgo_release as release

APP = ci.APPS["duckduckgo"]
JVM = "-Xmx6g -XX:+UseParallelGC -XX:ReservedCodeCacheSize=512m -Dfile.encoding=UTF-8"
SETTINGS = {"project": "", "tiered": JVM, "C1": JVM + " -XX:TieredStopAtLevel=1"}


def record(**fields):
    results.update(fields)
    print(json.dumps(fields), flush=True)
    Path("parity.json").write_text(json.dumps(results, indent=2) + "\n")


def gradle(template, project, phase, marker, setting):
    # Keep ci_apps' tasks, cache flags, no-daemon and worker count. Only the
    # Gradle JVM options vary during the untimed selection.
    previous = os.environ["GRADLE_OPTS"]
    if SETTINGS[setting]:
        os.environ["GRADLE_OPTS"] = previous + f' "-Dorg.gradle.jvmargs={SETTINGS[setting]}"'
    try:
        row = ci.run(APP, template, "gradle", project, phase, marker)
    finally:
        os.environ["GRADLE_OPTS"] = previous
    assert row["identity"] == results["identity"] and row["restored"]
    ddg.verify_apk(project.parent / "gradle.apk", {})
    return row


def build(template, project, phase, marker):
    # Same measured interval and command as ci_apps.run; retain the report
    # for complete diagnostic checks outside that interval.
    clean = phase == "clean"
    print(phase, "tandoor", marker, flush=True)
    start = time.monotonic()
    shutil.copytree(template, project, symlinks=True)
    ci.edit(project / APP.activity, marker)
    ready = time.monotonic()
    env = dict(os.environ, TANDOOR_CACHE="off" if clean else "on")
    flags = ["--once", "--locked", "--offline"] + (["--steps"] if clean else [])
    report = ddg.tandoor(project, APP.variant, "build", APP.module, *flags, env=env)
    apk = (project / report["apk"]).resolve(strict=True)
    assert report["signed"] and apk.is_relative_to(project)
    steps = report["steps"]
    hits = sum(s["why"] == "restored from the action cache" for s in steps)
    slowest = sorted(steps, key=lambda s: s["seconds"], reverse=True)[:5]
    built = time.monotonic()
    identity = ci.verify(apk, APP, marker)
    dest = project.parent / ("clean.apk" if clean else "tandoor.apk")
    shutil.copyfile(apk, dest)
    digest = ci.sha(dest)
    end = time.monotonic()
    assert identity == results["identity"] and ci.sha(project / "tandoor.lock") == results["lock"]
    ddg.verify_apk(apk, {})
    assert any(s["step"] == ":app apk" for s in steps)
    if clean:
        assert not hits and not any("from local seed" in s["why"] for s in steps)
        keys = set(report["libraryDexKeys"])
        assert keys and keys == ddg.dex_keys(Path(env["TANDOOR_STORE"])) and len(keys) == ddg.conversions(report)
    else:
        assert hits
    diagnostics = sorted(json.dumps(w, sort_keys=True) for w in report["warnings"])
    row = dict(phase=phase, tool="tandoor", marker=marker, identity=identity, sha256=digest,
               seconds=end-start, checkout=ready-start, build=built-ready, verify_stage=end-built, restored=hits,
               steps=len(steps), slowest=slowest, app=[s for s in steps if s["step"].startswith(":app ")],
               warnings=len(diagnostics), diagnostics_sha256=hashlib.sha256(json.dumps(diagnostics).encode()).hexdigest())
    print(json.dumps(row), flush=True)
    shutil.rmtree(project)
    return row, diagnostics


@contextmanager
def fresh_store(work):
    # Keep the same absolute paths for diagnostics and native debug info.
    store = Path(os.environ["TANDOOR_STORE"])
    assert store == Path(os.environ["RUNNER_TEMP"]) / "ddg-store"
    previous = work / "primed"
    store.rename(previous)
    store.mkdir()
    (previous / "files").rename(store / "files")
    try:
        yield
    finally:
        (store / "files").rename(previous / "files")
        shutil.rmtree(store)
        previous.rename(store)


def check_apks(work):
    left, right = work / "gradle.apk", work / "tandoor.apk"
    release.compare_resources(left, right)
    table = ci.resource_table(right)
    assert table == ci.resource_table(left)
    ids = table.count("\n    resource 0x")
    comparison = ci.compare("duckduckgo", left, right)
    assert ids and not comparison["differences"] and comparison["application_classes"] > 0
    return dict(resource_ids=ids, resource_differences=0, manifest_equal=True, xml_equal=True, **comparison)


def warning_diff(marker, warnings, expected):
    missing = Counter(expected) - Counter(warnings)
    extra = Counter(warnings) - Counter(expected)
    if missing or extra:
        details = {k: [json.loads(s) for s in delta.elements()] for k, delta in [("missing", missing), ("extra", extra)]}
        Path(f"parity-{marker}-diagnostics.json").write_text(json.dumps(details, indent=2) + "\n")
        def lines(delta):
            return [line for item in delta.elements() for line in json.loads(item)["message"].splitlines()]
        for line in list(unified_diff(lines(missing), lines(extra), "clean", "warm", lineterm=""))[:90]:
            print(line)
    return dict(diagnostics_equal=warnings == expected, missing_warnings=sum(missing.values()),
                extra_warnings=sum(extra.values()))


def validate(work):
    source = Path("upstream").resolve()
    original, checkout = work / "original", work / "checkout"
    ddg.checkout(source, original)
    ref = ci.run(APP, original, "gradle", checkout, "prime", "")
    record(identity=ref["identity"])
    template = ci.prepare("duckduckgo", source, work, work, original)
    record(lock=ci.sha(template / "tandoor.lock"))
    gradle(original, checkout, "offline-prime", "", "project")
    warm = ci.run(APP, template, "tandoor", checkout, "prime", "")
    assert warm["identity"] == ref["identity"]
    record(prime=check_apks(work))
    trials = {setting: gradle(original, checkout, "tune", f"TandoorCiEdit{i}", setting)["seconds"]
              for i, setting in enumerate(SETTINGS, 3)}
    chosen = min(trials, key=trials.get)
    record(tuning_seconds=trials, settings=SETTINGS, chosen=chosen)
    rows, comparisons = [], []
    for i, order in enumerate([("gradle", "tandoor"), ("tandoor", "gradle")], 1):
        marker = f"TandoorCiEdit{i}"
        for tool in order:
            if tool == "gradle":
                baseline = gradle(original, checkout, "measure", marker, chosen)
                rows.append(baseline)
            else:
                edited, warnings = build(template, checkout, "measure", marker)
                rows.append(edited)
        comparison = check_apks(work)
        comparison.update(marker=marker, ratio=edited["seconds"] / baseline["seconds"],
                          gap_seconds=edited["seconds"] - baseline["seconds"] / 4)
        comparisons.append(comparison)
        record(runs=rows, comparisons=comparisons)
        with fresh_store(work):
            clean, expected = build(template, checkout, "clean", marker)
        rows.append(clean)
        comparison.update(signed_bytes_equal=(work / "tandoor.apk").read_bytes() == (work / "clean.apk").read_bytes(),
                          **warning_diff(marker, warnings, expected))
        record(runs=rows, comparisons=comparisons)
    record(**ci.summarize(rows))
    assert all(c["signed_bytes_equal"] and c["diagnostics_equal"] for c in comparisons)


if __name__ == "__main__":
    if os.environ["RUNNER_ENVIRONMENT"] != "github-hosted" or not __debug__:
        raise SystemExit("Use a hosted runner with assertions enabled")
    assert os.environ["DDG_REVISION"] == APP.revision == ddg.REVISION
    for key in ("TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(key, None)
    results = {}
    record(revision=APP.revision, variant=APP.variant, fix=os.environ["FIX_SHA"], driver=os.environ["GITHUB_SHA"],
           engine=ci.sha(Path(shutil.which("tandoor"))), image=os.getenv("ImageVersion"))
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as tmp:
        validate(Path(tmp).resolve())
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        print("### DuckDuckGo playDebug — strict parity passed\n\n```json\n" + json.dumps(results, indent=2) + "\n```", file=summary)
