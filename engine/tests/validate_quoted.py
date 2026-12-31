"""Single verification of the pinned playDebug APK. No performance measurements."""
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile

import ci_apps as ci
import duckduckgo_build as ddg
import duckduckgo_release as release

APP = ci.APPS["duckduckgo"]
EDIT = "TandoorCiEdit1"


def record(**fields):
    results.update(fields)
    print(json.dumps(fields), flush=True)
    Path("parity.json").write_text(json.dumps(results, indent=2) + "\n")


def build(template, project, phase):
    clean = phase == "clean"
    shutil.copytree(template, project, symlinks=True)
    ci.edit(project / APP.activity, EDIT)
    env = dict(os.environ, TANDOOR_CACHE="off" if clean else "on")
    print("Building", phase, flush=True)
    report = ddg.tandoor(project, APP.variant, "build", APP.module, "--once", "--locked", "--offline", "--steps", env=env)
    assert ci.sha(project / "tandoor.lock") == results["lock"]
    assert report["signed"]
    apk = (project / report["apk"]).resolve(strict=True)
    assert apk.is_relative_to(project)
    assert ci.verify(apk, APP, EDIT) == results["identity"]
    ddg.verify_apk(apk, {})
    steps = report["steps"]
    hits = sum(s["why"] == "restored from the action cache" for s in steps)
    assert any(s["step"] == ":app apk" for s in steps)
    if clean:
        assert not hits and not any("from local seed" in s["why"] for s in steps)
        keys = set(report["libraryDexKeys"])
        assert keys and keys == ddg.dex_keys(Path(env["TANDOOR_STORE"])) and len(keys) == ddg.conversions(report)
    else:
        assert hits
    dest = project.parent / (phase + ".apk")
    shutil.copyfile(apk, dest)
    diagnostics = sorted(json.dumps(w, sort_keys=True) for w in report["warnings"])
    record(**{phase: dict(sha256=ci.sha(dest), warnings=len(diagnostics), steps=len(steps), restored=hits,
                          diagnostics_sha256=hashlib.sha256(json.dumps(diagnostics).encode()).hexdigest())})
    shutil.rmtree(project)
    return dest, diagnostics


def validate(work):
    source = Path("upstream").resolve()
    original = work / "original"
    checkout = work / "checkout"
    ddg.checkout(source, original)
    ref = ci.run(APP, original, "gradle", checkout, "prime", EDIT)
    gradle = work / "gradle.apk"
    ddg.verify_apk(gradle, {})
    record(gradle=ref["sha256"], identity=ref["identity"])
    template = ci.prepare("duckduckgo", source, work, work, original)
    record(lock=ci.sha(template / "tandoor.lock"))
    ci.run(APP, template, "tandoor", checkout, "prime", "")
    edited, warnings = build(template, checkout, "incremental")
    # Also run the release checker, which has no debug exceptions and
    # checks each binary XML document, including the manifest.
    failures = []
    try:
        release.compare_resources(gradle, edited)
        table = ci.resource_table(edited)
        assert table == ci.resource_table(gradle)
        ids = table.count("\n    resource 0x")
        assert ids > 0
        record(resource_ids=ids, resource_differences=0, manifest_equal=True, xml_equal=True)
    except (AssertionError, ValueError, KeyError) as err:
        failures.append("resources: " + str(err)[:2000])
        print(failures[-1])
    try:
        comparison = ci.compare("duckduckgo", gradle, edited)
        record(comparison=comparison)
        assert not comparison["differences"] and comparison["application_classes"] > 0
    except (ValueError, AssertionError) as err:
        failures.append("APK comparison: " + str(err)[:1000])
        print(failures[-1])
    # Use the same absolute paths (including native debug info), same
    # signing identity, empty store and checkout, and only shared downloads.
    store = Path(os.environ["TANDOOR_STORE"])
    assert store == Path(os.environ["RUNNER_TEMP"]) / "ddg-store"
    store.rename(work / "old-store")
    store.mkdir()
    (work / "old-store/files").rename(store / "files")
    shutil.rmtree(work / "old-store")
    clean, expected = build(template, checkout, "clean")
    missing = Counter(expected) - Counter(warnings)
    extra = Counter(warnings) - Counter(expected)
    record(signed_bytes_equal=edited.read_bytes() == clean.read_bytes(), diagnostics_equal=warnings == expected,
           missing_warnings=sum(missing.values()), extra_warnings=sum(extra.values()), failures=failures)
    for name, delta in [("missing", missing), ("extra", extra)]:
        for warning, count in delta.most_common(4):
            print(name, count, warning[:400])
    assert results["signed_bytes_equal"] and results["diagnostics_equal"] and not failures


if __name__ == "__main__":
    if os.environ["RUNNER_ENVIRONMENT"] != "github-hosted" or not __debug__:
        raise SystemExit("Use a hosted runner with assertions enabled")
    assert os.environ["DDG_REVISION"] == APP.revision == ddg.REVISION
    for key in ("TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(key, None)
    results = {}
    record(revision=APP.revision, variant=APP.variant, fix=os.environ["FIX_SHA"], driver=os.environ["GITHUB_SHA"],
           engine=ci.sha(Path(shutil.which("tandoor"))))
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as tmp:
        validate(Path(tmp).resolve())
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        print("### DuckDuckGo playDebug — strict parity passed\n\n```json\n" + json.dumps(results, indent=2) + "\n```", file=summary)
