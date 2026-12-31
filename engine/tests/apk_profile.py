from local_race import prepare_projects
from pathlib import Path
import os, tempfile
temp = Path(os.environ["RUNNER_TEMP"])
arm = prepare_projects("duckduckgo",temp)["main"]
arm.build("prime", 0, offline=False)
try:
    arm.build("restart",0)
    for i in range(1,3):
        for case, rev in (("warm",50+i), ("app-body",i), ("undo",50+i)):
            arm.edits.change("app-body",rev)
            arm.build(case,i,same="warm" if case=="undo" else None,marker=f"local_app_{rev}_body")
        with tempfile.TemporaryDirectory(dir=temp) as tmp:
            switch = arm.edits.branches(Path(tmp)/"branches", i)
            arm.build("seed-b",i)
            switch("a")
            arm.build("seed-a",i,same="warm")
            switch("b")
            arm.build("branch",i,same="seed-b")
        arm.edits.change("value",i)
        arm.build("value",i)
finally:
    arm.stop()
    print(Path("/tmp/apk-trace.txt").read_text())
