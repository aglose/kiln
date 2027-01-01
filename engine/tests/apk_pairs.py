"""Isolate debug APK packaging in three of the local race's editing sessions."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

import local_race as race


def warm(self):
    # APK-only race. Do not resolve or compile unrelated tests.
    try:
        self.build("prime", 0, offline=False)
        self.build("prime", 0)
    finally:
        self.stop()


def session(arm, rev):
    e = arm.edits
    arm.hashes.clear()
    arm.reports.clear()
    diagnostics = {}
    outputs = {}
    run = race.run

    def timed(root, env, args):
        stdout, row = run(root, env, args)
        if args[:2] == ["tandoor", "build"]:
            data = json.loads(stdout)
            warnings = json.dumps(data["warnings"], sort_keys=True)
            for path, label in ((root, "project"), (env["TANDOOR_OUT"], "out"), (env["TANDOOR_STORE"], "store")):
                warnings = warnings.replace(str(path), "<" + label + ">")
            diagnostics[len(diagnostics)] = sorted(json.dumps(w,sort_keys=True) for w in json.loads(warnings))
            row["warning_count"] = len(data["warnings"])
            outputs["apk"] = root / data["apk"]
            row["apk_bytes"] = outputs["apk"].stat().st_size
        return stdout, row

    rows = {}
    race.run = timed
    try:
        rows["restart"] = arm.build("restart", rev)
        hot = 50 + rev
        e.change("app-body", hot)
        rows["first"] = arm.build("warm", rev, marker=f"local_app_{hot}_body")
        rows["unchanged"] = arm.build("unchanged", rev, same="warm")
        e.change("app-body", rev)
        rows["app-body"] = arm.build("app-body", rev, marker=f"local_app_{rev}_body")
        e.change("app-body", hot)
        rows["undo"] = arm.build("undo", rev, same="warm", marker=f"local_app_{hot}_body")
        with TemporaryDirectory(dir=arm.temp) as tmp:
            switch = e.branches(Path(tmp) / "branches", rev)
            rows["redo"] = arm.build("seed-b", rev, marker=f"local_app_{rev}_body")
            switch("a")
            rows["seed-a"] = arm.build("seed-a", rev, same="warm", marker=f"local_app_{hot}_body")
            switch("b")
            rows["branch"] = arm.build("branch", rev, same="seed-b", marker=f"local_app_{rev}_body")
        e.change("value", rev)
        rows["value"] = arm.build("value", rev)
        if outputs:
            tools = Path(os.environ["ANDROID_HOME"]) / "build-tools/36.0.0"
            subprocess.run([tools / "apksigner", "verify", outputs["apk"]], check=True, capture_output=True)
            subprocess.run([tools / "zipalign", "-c", "4", outputs["apk"]], check=True, capture_output=True)
        return rows, diagnostics
    finally:
        race.run = run
        arm.stop()


def compare():
    assert os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
    app = os.environ["APP"]
    temp = Path(os.environ["RUNNER_TEMP"])
    runner = int(os.environ["RUNNER_INDEX"])
    stability = app == "homesafe"
    arms = race.prepare_projects(app, temp, stability=stability)
    race.Arm.warm = warm
    for tool in race.order(0, runner):
        arms[tool].warm()
    trials = race.tune(arms["gradle"])
    samples = []
    main, candidate = arms["main"], arms["candidate"]
    for rev in (1, 2, 3):
        rows = {}
        warnings = {}
        for tool in race.order(rev - 1, runner):
            rows[tool], warnings[tool] = session(arms[tool], rev)
        if stability:
            race.local_stability.compare(arms, "value")
        if main.hashes != candidate.hashes:
            raise ValueError("signed APK bytes differ")
        if warnings["main"].keys() != warnings["candidate"].keys() or len(warnings["main"]) != len(rows["main"]):
            raise ValueError("missing diagnostic checks")
        for index, values in warnings["main"].items():
            if values != warnings["candidate"][index]:
                raise ValueError("different warnings at step " + str(index))
        samples.append(rows)
        print("Equal signed APKs and warnings for session", rev)
        Path("metrics.json").write_text(json.dumps(dict(
            app=app, runner=runner, stability=stability, main=os.environ["MAIN_SHA"], candidate=os.environ["CANDIDATE_SHA"],
            tuning=trials, setting=arms["gradle"].setting, samples=samples), indent=2))
    for arm in (main, candidate):
        arm.build("clean", rev, clean=True, same="value")
        shutil.rmtree(temp / f"clean-{rev}")
    print("Both clean signed APKs match")
    race.report(samples, app, stability, [])


if __name__ == "__main__":
    compare()
