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
            (folder/"profile.txt").unlink(missing_ok=True)
            ic_before = (folder/"ic/last-build.bin").exists()
        row = arm.build("test", method)
        if arm.tool != "gradle":
            steps = [{"step": k, "seconds": v} for k,v in state().items() if before.get(k)!=v]
            row["steps"] = race.profile(steps)
            row["test_step"] = sum(s["seconds"] for s in steps if s["step"].endswith(" test"))
            row["forks"] = sum(" test fork " in s["step"] for s in steps)
            row["ic_before"] = ic_before
            if (folder/"profile.txt").exists():
                values = (folder/"profile.txt").read_text().split()
                keys = "prior_metro other_compiler chain_loaded chain_compiled chain_ic ic changes same sources modified tracked snapshots plugins kmp loaded_classes chain_ms prepare_ms session_ms operation_ms close_ms lookup_ms".split()
                row["compiler"] = {key: int(v) if v.isdigit() else v for key,v in zip(keys,values,strict=True)}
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
        if arm.tool == "candidate":
            rows["flags"] = json.loads((output / "profile-flags").read_text())
            print("flags", rows["flags"])
        for step in ("test", "second-edit"):
            assert rows[step]["compiler"]["ic"] == ("true" if arm.tool == "main" else "false")
            assert rows[step]["compiler"]["changes"] == "unknown"
        if revision == 3:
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
    (temp/"bin/candidate").mkdir()
    (temp/"bin/candidate/tandoor").symlink_to(temp/"bin/main/tandoor")
    warmup = {}
    for key in ("main","candidate"):
        arm=arms[key]
        try:
            warmup[key]=[arm.build("prime",0,offline=False)]
            if key=="candidate":
                (Path(arm.env["TANDOOR_OUT"]) / arm.project.variant / "profile-no-ic").touch()
            warmup[key].extend([arm.build("test",0,offline=False),arm.build("prime",0),arm.build("test",0)])
        finally:
            arm.stop()
    samples=[]
    for i in range(1,4):
        order = ("main","candidate") if i%2 else ("candidate","main")
        proof = {key:{} for key in order}
        pair = {k: session(arms[k], i, proof[k]) for k in order}
        pair["same"] = {case:{name:value == proof["candidate"][case][name] for name,value in row.items()} for case,row in proof["main"].items()}
        print("comparison",pair["same"])
        samples.append(pair)
        result = dict(app=app, revision=os.environ["MAIN_SHA"], warmup=warmup, setting="compiler-only", samples=samples)
        Path("metrics.json").write_text(json.dumps(result, indent=2))
    arms["main"].build("clean", i, clean=True, same="manifest")
    assert arms["main"].hashes["clean"] == arms["candidate"].hashes["manifest"]


try:
    profile()
except Exception as e:
    if os.environ["APP"] == "homesafe":
        sys.exit(type(e).__name__)
    raise
