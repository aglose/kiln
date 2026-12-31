"""Screen the local test and manifest cases on the same machine, without artifact data from either app."""
import json
import os
from pathlib import Path
import sys
import shutil
import subprocess
import hashlib
import local_race as race


def session(arm, revision, evidence):
    app = arm.edits.app
    edits = arm.edits
    output = Path(arm.env["TANDOOR_OUT"]) / arm.project.variant if arm.tool != "gradle" else None
    folder = output / (arm.project.test_module[1:].replace(":", "/") + "@test") if output else None

    def products():
        def digest(file):
            return hashlib.sha256(file.read_bytes()).hexdigest()
        classes = {f.relative_to(folder): digest(f) for f in (folder/"kotlin").rglob("*") if f.is_file()}
        assert classes
        return dict(classes=classes, names=digest(folder/"names"), warnings=arm.warnings)

    def state():
        if arm.tool == "gradle":
            return {}
        path = Path(arm.env["TANDOOR_OUT"]) / arm.project.variant / "state.json"
        return json.loads(path.read_bytes())["took"]

    def test(method):
        before = state()
        if folder:
            ic_before = (folder/"ic/last-build.bin").exists()
        row = arm.build("test", method)
        if arm.tool != "gradle":
            steps = [{"step": k, "seconds": v} for k,v in state().items() if before.get(k)!=v]
            row["steps"] = race.profile(steps)
            row["test_step"] = sum(s["seconds"] for s in steps if s["step"].endswith(" test"))
            row["forks"] = sum(" test fork " in s["step"] for s in steps)
            row["ic_before"] = ic_before
            row["ic_after"] = (folder/"ic").exists()
            print("test profile", row)
        return row

    def checked(label, method):
        row = test(method)
        evidence[label] = products()
        return row

    try:
        rows = {}
        edits.change("low-body", revision-1)
        edits.change("manifest", revision-1)
        edits.change("test", revision-1)
        if revision > 1:
            edits.test.write_text(edits.test.read_text().replace(f"revision{revision-1}()", f"revision{revision+9}()"))
        rows["restart"] = arm.build("restart", revision)
        edits.change("low-body", revision)
        rows["warm"] = arm.build("warm", revision, marker=f"local_low_{revision}_body")
        rows["unchanged"] = arm.build("unchanged", revision, same="warm")
        edits.change("manifest", revision)
        rows["manifest"] = arm.build("manifest", revision)
        edits.change("test", revision)
        rows["test"] = checked("test",revision)
        rows["repeat"] = checked("repeat",revision)
        other = revision + 10
        edits.test.write_text(edits.test.read_text().replace(f"revision{revision}()", f"revision{other}()"))
        rows["second-edit"] = checked("second-edit", other)
        rows["warm-total"] = sum(rows[k]["seconds"] for k in ("restart","warm","unchanged","manifest","test","repeat","second-edit"))
        if revision == 5:
            good = edits.test.read_text()
            for label, broken in [("assertion",good.replace("check(", "check(!(").replace(")\n    }", "))\n    }")),
                                  ("compile",good.replace("check(", "noSuchMethodForProbe("))]:
                edits.test.write_text(broken)
                result = subprocess.run(race.command(arm.project,arm.tool,arm.setting,True,True), cwd=arm.root,env=arm.env,capture_output=True,timeout=600)
                d=json.loads(result.stdout)
                print(label, result.returncode, d["failed"], len(d["broken"]))
                assert result.returncode and not d["ok"]
                if label=="assertion":
                    assert d["failed"]==1 and d["failures"][0]["name"]==f"revision{other}"
                else:
                    assert d["broken"]
                evidence[label] = {k:d[k] for k in ("passed","failed","skipped","failures","broken","warnings")}
                edits.test.write_text(good)
                rows[label+"-recovery"]=checked(label+"-recovery",other)
        return rows
    finally:
        arm.stop()


def profile():
    app = os.environ["APP"]
    temp = Path(os.environ["RUNNER_TEMP"])
    arms = race.prepare_projects(app, temp)
    assert app == "homesafe"
    arms["candidate"].edits = arms["main"].edits
    arms["candidate"].root = arms["main"].root
    warmup = {}
    runner = int(os.environ["RUNNER_INDEX"]) + int(os.environ["REVERSE"]=="true")
    for key in race.order(0, runner, ("main","candidate")):
        arm=arms[key]
        try:
            warmup[key]=[arm.build("prime",0,offline=False)]
            warmup[key].extend([arm.build("test",0,offline=False),arm.build("prime",0),arm.build("test",0)])
        finally:
            arm.stop()
    samples=[]
    for i in range(1,6):
        order = race.order(i-1,runner,("main","candidate"))
        proof = {key:{} for key in order}
        pair = {k: session(arms[k], i, proof[k]) for k in order}
        pair["same"] = {case:{name:value == proof["candidate"][case][name] for name,value in row.items()} for case,row in proof["main"].items()}
        print("comparison",pair["same"])
        samples.append(pair)
        result = dict(app=app, revision=os.environ["MAIN_SHA"], warmup=warmup, candidate=os.environ["CANDIDATE_SHA"], small=race.SMALL, setting="release-pair", samples=samples)
        Path("metrics.json").write_text(json.dumps(result, indent=2))
    main = arms["main"]
    main.build("clean", i, clean=True, same="manifest")
    main.build("test", i+10, clean=True,clean_dir=temp/f"clean-{i}")
    at=temp / f"clean-{i}" / main.project.variant / (main.project.test_module[1:].replace(":","/")+"@test")
    classes={f.relative_to(at):hashlib.sha256(f.read_bytes()).hexdigest() for f in (at/"kotlin").rglob("*") if f.is_file()}
    clean=dict(classes=classes, names=hashlib.sha256((at/"names").read_bytes()).hexdigest(),warnings=main.warnings)
    result["clean"]={key:{k:v == proof[key]["second-edit"][k] for k,v in clean.items()} for key in ("main","candidate")}
    print("clean",result["clean"])
    Path("metrics.json").write_text(json.dumps(result, indent=2))
    assert all(all(row.values()) for pair in samples for row in pair["same"].values())
    assert all(all(row.values()) for row in result["clean"].values())
    for pair in samples:
        for key in ("main", "candidate"):
            for step in ("test","second-edit"):
                assert pair[key][step]["ic_after"]==(key=="main") and pair[key][step]["steps"]["kotlin"]>0
    assert arms["main"].hashes["clean"] == arms["candidate"].hashes["manifest"]


try:
    profile()
except Exception as e:
    if os.environ["APP"] == "homesafe":
        sys.exit(type(e).__name__)
    raise
