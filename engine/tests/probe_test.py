"""Screen the local test and manifest cases on the same machine, without artifact data from either app."""
import json
import os
from pathlib import Path
import sys
import local_race as race


def session(arm, revision):
    app = arm.edits.app
    edits = arm.edits
    def state():
        if arm.tool == "gradle":
            return {}
        path = Path(arm.env["TANDOOR_OUT"]) / arm.project.variant / "state.json"
        return json.loads(path.read_bytes())["took"]

    def test(method):
        before = state()
        row = arm.build("test", method)
        if arm.tool != "gradle":
            steps = [{"step": k, "seconds": v} for k,v in state().items() if before.get(k)!=v]
            row["steps"] = race.profile(steps)
            row["test_step"] = sum(s["seconds"] for s in steps if s["step"].endswith(" test"))
            row["forks"] = sum(" test fork " in s["step"] for s in steps)
            print("test profile", row)
        return row

    try:
        arm.build("restart", revision)
        # HomeSafe's assertion checks the current lower module string.
        level = "low" if app == "homesafe" else "app"
        edits.change(level+"-body", revision)
        arm.build("warm", revision, marker=f"local_{level}_{revision}_body")
        arm.build("unchanged", revision, same="warm")
        edits.change("manifest", revision)
        manifest = arm.build("manifest", revision)
        edits.change("test", revision)
        first = test(revision)
        unchanged = test(revision)
        other = revision + 10
        text = edits.test.read_text()
        assert text.count(f"revision{revision}()") == 1
        edits.test.write_text(text.replace(f"revision{revision}()", f"revision{other}()"))
        return {"manifest": manifest, "test": first, "repeat": unchanged, "second-edit": test(other)}
    finally:
        arm.stop()


def profile():
    app = os.environ["APP"]
    temp = Path(os.environ["RUNNER_TEMP"])
    arms = race.prepare_projects(app, temp)
    for tool in ["gradle", "main"]:
        arms[tool].warm()
    tuning = race.tune(arms["gradle"])
    samples = []
    for i in range(1,4):
        order = race.order(i-1, 1, ("gradle","main"))
        samples.append({k: session(arms[k], i) for k in order})
        result = dict(app=app, revision=os.environ["MAIN_SHA"], tuning=tuning, setting=arms["gradle"].setting, samples=samples)
        Path("metrics.json").write_text(json.dumps(result, indent=2))
    arms["main"].build("clean", i, clean=True, same="manifest")


try:
    profile()
except Exception as e:
    if os.environ["APP"] == "homesafe":
        sys.exit(type(e).__name__)
    raise
