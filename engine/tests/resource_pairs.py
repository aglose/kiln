"""Resource-only local race. The benchmark inputs, commands and timers are the local race's."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

import local_race as race


def warm(self):
    try:
        self.build("prime", 0, offline=False)
        self.build("prime", 0)
    finally:
        self.stop()


def session(arm, rev, clean=False):
    run = race.run
    rows, evidence = {}, {}
    case = ""

    def measured(root, env, args):
        stdout, row = run(root, env, args)
        if args[:2] == ["tandoor", "build"]:
            data = json.loads(stdout)
            warnings = json.dumps(data["warnings"], sort_keys=True)
            for path, label in ((root, "project"), (env["TANDOOR_OUT"], "out"), (env["TANDOOR_STORE"], "store")):
                warnings = warnings.replace(str(path), "<" + label + ">")
            diagnostics = sorted(json.dumps(w, sort_keys=True) for w in json.loads(warnings))
            out = Path(env["TANDOOR_OUT"]) / arm.project.variant / arm.project.app
            files = tuple(race.sha256(out / name) for name in ("linked.ap_", "R-all.txt", "R-all.jar"))
            evidence[case] = files, diagnostics
            row["warnings"] = len(diagnostics)
            row["warning_digest"] = hashlib.sha256(json.dumps(diagnostics).encode()).hexdigest()
            row["archive_bytes"] = (out / "linked.ap_").stat().st_size
            link = next((s for s in data["steps"] if s["step"] == arm.project.module + " link"), None)
            if link:
                row["link_mode"] = {"manifest metadata changed": "metadata",
                                    "linked resource symbols unchanged": "same-r",
                                    "restored from the action cache": "cache"}.get(link["why"], "full")
                print("link", row["link_mode"], "warnings", len(diagnostics), flush=True)
            if case in ("manifest", "clean"):
                tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
                apk = root / data["apk"]
                for tool, flags in (("apksigner", ["verify"]), ("zipalign", ["-c", "4"])):
                    subprocess.run([tools / tool, *flags, apk], capture_output=True, check=True)
        return stdout, row

    race.run = measured
    try:
        if clean:
            case = "clean"
            rows[case] = arm.build(case, rev, clean=True, same="manifest")
        else:
            arm.hashes.clear()
            case = "restart"
            rows[case] = arm.build(case, rev)
            # Warm the merger and resource linker on a distinct input. No Kotlin changes.
            case = "warm"
            arm.edits.change("manifest", 100 + rev)
            rows[case] = arm.build(case, rev)
            case = "unchanged"
            rows[case] = arm.build(case, rev, same="warm")
            for case in ("value", "new-resource", "manifest"):
                arm.edits.change(case, rev)
                rows[case] = arm.build(case, rev)
        return rows, evidence
    finally:
        race.run = run
        if clean:
            shutil.rmtree(arm.temp / f"clean-{rev}")
        else:
            arm.stop()


def compare():
    assert os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
    app = os.environ["APP"]
    temp = Path(os.environ["RUNNER_TEMP"])
    runner = int(os.environ["RUNNER_INDEX"]) + (os.getenv("REVERSE") == "true")
    race.Arm.warm = warm
    arms = race.prepare_projects(app, temp)
    for tool in race.order(0, runner):
        arms[tool].warm()
    trials = race.tune(arms["gradle"])
    samples = []
    result = dict(app=app, runner=runner, main=os.environ["MAIN_SHA"], candidate=os.environ["CANDIDATE_SHA"],
                  tuning=trials, setting=arms["gradle"].setting, samples=samples)
    for rev in range(1, 5):
        rows, evidence = {}, {}
        for tool in race.order(rev - 1, runner):
            rows[tool], evidence[tool] = session(arms[tool], rev)
        if arms["main"].hashes != arms["candidate"].hashes:
            raise ValueError("signed APK bytes differ")
        for case, (files, warnings) in evidence["main"].items():
            other, notes = evidence["candidate"][case]
            if files != other or warnings != notes:
                raise ValueError(f"{case}: differing linked bytes={files != other}, warnings={warnings != notes}")
        samples.append(rows)
        print("Equal APKs, linked files and warnings in session", rev, flush=True)
        Path("metrics.json").write_text(json.dumps(result, indent=2))
    checks = {}
    for tool in ("candidate", "main"):
        rows, clean = session(arms[tool], rev, clean=True)
        if clean["clean"][0] != evidence[tool]["manifest"][0]:
            raise ValueError("linked files differ from own clean build")
        checks[tool] = clean["clean"][1]
        result[tool + "_clean"] = rows
    if checks["candidate"] != checks["main"]:
        raise ValueError("clean warnings differ")
    print("Both clean signed APKs and linked outputs match. Clean warnings agree.", flush=True)
    Path("metrics.json").write_text(json.dumps(result, indent=2))


if __name__ == "__main__":
    compare()
