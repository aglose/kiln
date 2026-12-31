import json
import os
from pathlib import Path
import sys
import local_race as race

def profile():
    app = os.environ["APP"]
    temp = Path(os.environ["RUNNER_TEMP"])
    arms = race.prepare_projects(app, temp)
    arm = arms["main"]
    if app == "duckduckgo": arms["gradle"].stop()
    out = Path(arm.env["TANDOOR_OUT"])
    def state():
        path = out / arm.project.variant / "state.json"
        return json.loads(path.read_bytes())["took"]
    def edit(i):
        arm.edits.change("test", i)
        before = state()
        row = arm.build("test", i)
        steps = [{"step": k, "seconds": v} for k,v in state().items() if before.get(k)!=v]
        row["steps"] = race.profile(steps)
        row["junit"] = sum(step["seconds"] for step in steps if step["step"].endswith(" test"))
        row["forks"] = sum(" test fork " in step["step"] for step in steps)
        files = [f for f in out.rglob("results.txt") if f.is_file()]
        row["discovered"] = sum(l.startswith("begin\t") for f in files for l in f.read_text().splitlines())
        print("profile", row)
        return row
    arm.build("test", 0, offline=False)
    arm.build("test", 0)
    samples = []
    for i in range(3):
        arm.stop()
        arm.build("test", i*2)
        samples.append([edit(i*2+1),edit(i*2+2)])
    arm.stop()
    Path("metrics.json").write_text(json.dumps(samples, indent=2))
try:
    profile()
except Exception as e:
    if os.environ["APP"] == "homesafe":
        sys.exit(type(e).__name__)
    raise
