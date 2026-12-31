"""Screen the local test and manifest cases on the same machine, without artifact data from either app."""
import json
import os
from pathlib import Path
import sys
import shutil
import subprocess
import hashlib
import local_race as race


def session(arm, revision):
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
        second = test(other)
        rows = {"manifest": manifest, "test": first, "repeat": unchanged, "second-edit": second}
        if not folder: return rows
        reference = products()
        force = output/"profile-force"
        off = output/"profile-no-ic"
        force.touch()
        def compare(label):
            now = products()
            rows[label+"-same"] = {k: reference[k] == now[k] for k in reference}
            print(label, rows[label+"-same"])
        try:
            modes = ["whole"]
            if second.get("compiler",{}).get("kmp") == "true" and second["compiler"]["ic"] == "true":
                modes = ["whole","no-ic"] if revision%2 else ["no-ic","whole"]
            for mode in modes:
                if mode == "no-ic": off.touch()
                else: off.unlink(missing_ok=True)
                shutil.rmtree(folder)
                rows[mode] = test(other)
                compare(mode)
            if off.exists():
                off.unlink()
                shutil.rmtree(folder)
                test(other)
                compare("reset")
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
                    edits.test.write_text(good)
                    rows[label+"-recovery"]=test(other)
                    compare(label+"-recovery")
        finally:
            off.unlink(missing_ok=True)
            force.unlink(missing_ok=True)
        return rows
    finally:
        arm.stop()


def profile():
    app = os.environ["APP"]
    temp = Path(os.environ["RUNNER_TEMP"])
    arms = race.prepare_projects(app, temp)
    if app == "duckduckgo": arms["gradle"].stop()
    arms["main"].warm()
    tuning = {}
    samples = []
    for i in range(1,4):
        order = ("main",)
        samples.append({k: session(arms[k], i) for k in order})
        result = dict(app=app, revision=os.environ["MAIN_SHA"], tuning=tuning, setting="compiler-only", samples=samples)
        Path("metrics.json").write_text(json.dumps(result, indent=2))
    arms["main"].build("clean", i, clean=True, same="manifest")


try:
    profile()
except Exception as e:
    if os.environ["APP"] == "homesafe":
        sys.exit(type(e).__name__)
    raise
