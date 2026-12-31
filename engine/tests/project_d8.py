"""Only numeric measurements leave the runner. Build and keep the program here only."""
from collections import Counter
import json
import os
from pathlib import Path
import sys
import time
import subprocess
import clean_race as race

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import native_program as native

app, case, *_ = race.config()
module = race.MODULE[app]
engine = Path(os.environ["RUNNER_TEMP"]) / "engine"
program = Path(os.environ["RUNNER_TEMP"]) / "program"
race.prepare()
race.fresh("tandoor")
env = race.environment("tandoor")
race.run(race.APP, env, race.command("tandoor", False), "downloads")
race.stop_all()
race.fresh("tandoor")
race.forget_derived()
env.update(GRAALVM_HOME=os.environ["GRAALVM_HOME"], TANDOOR=str(engine / "tandoor"))
start = time.monotonic()
probe = """
import sys, tempfile, json, os
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import native_program as n
def inspect(project, folder, args, pin):
    with tempfile.TemporaryDirectory(prefix="check-d8-") as tmp:
        path = Path(tmp) / "build"
        a, _ = n.build(project, path, args)
        b, stats = n.build(project, path, args, folder, pin)
        n.used(stats)
        print("COUNTS", json.dumps(n.differences(a,b)))
        if a != b:
            c, _ = n.build(project, path, args)
            print("CONTROL", json.dumps(n.differences(a,c)))
            print("REVERSE", json.dumps(n.differences(b,c)))
            if sys.argv[5] == "kotlinconf":
                print("PUBLIC", [k for k in a.keys() | b.keys() if a.get(k) != b.get(k)][:12])
                if a["warnings"] != b["warnings"]:
                    for x,y in ((a,b),(b,a)):
                        print("PUBLIC", [w["message"][:150] for w in x["warnings"] if w not in y["warnings"]][:3])
            raise RuntimeError("native parity")
n.check=inspect
n.make(Path(sys.argv[2]),Path(sys.argv[3]),[sys.argv[4]])
"""
r = subprocess.run([sys.executable, "-Bu", "-c", probe, Path(native.__file__).parent, race.APP, program, module, app],
                   env=env, cwd=race.APP, capture_output=True, timeout=4200)
for line in r.stdout.decode(errors="replace").splitlines():
    if line.startswith(("COUNTS ", "CONTROL ", "REVERSE ")) or (app == "kotlinconf" and line.startswith("PUBLIC ")):
        print(line)
if r.returncode:
    if app == "kotlinconf":
        print(r.stderr[-900:].decode(errors="replace"))
    raise race.Failed("D8 build or validation failed")
print("Build, train and check", round(time.monotonic() - start, 2))
pin = native.sha256(program / "manifest.json")
rows = []
first = None
for i in range(3):
    order = ("baseline", "tandoor")
    for which in order[::1 if (i + (app == "homesafe")) % 2 else -1]:
        race.fresh("tandoor")
        race.forget_derived()
        race.settle()
        env = race.environment("tandoor")
        if which == "tandoor":
            env.update(TANDOOR_NATIVE=str(program), TANDOOR_NATIVE_SHA256=pin)
        result, metrics = race.measured(race.APP, env, race.command("tandoor", True, engine=which), which)
        race.stop_all()
        data = json.loads(result)
        if which == "tandoor":
            native.used(data.get("nativeD8", {}))
        files = native.outputs(race.APP / ".tandoor", race.STORE)
        # Store paths include the worker's source digest, which differs from main.
        # Compare their full multiset of names relative to the key, plus file digests.
        made = Counter()
        for f, digest in files.items():
            parts = Path(f).parts
            name = f if parts[0] == ".tandoor" else "/".join([parts[1], *parts[3:]])
            made[name, digest] += 1
        if not any(path.endswith(".apk") for path in files) or not any(path.endswith(".dex") for path in files):
            raise race.Failed("missing APK or dex output")
        current = (made, data["warnings"])
        if first is None:
            first = current
        row = dict(round=i + 1, engine=which, files=len(files), native=data.get("nativeD8"),
                   same=current == first, warnings=data["warnings"] == first[1], **metrics)
        if current != first:
            delta = (made - first[0]) + (first[0] - made)
            suffixes = [Path(p).suffix for (p, _) in delta]
            row["diff"] = {s:suffixes.count(s) for s in [".dex", ".apk", ".jar", ".class", ".txt", ".json"]}
            row["other"] = len(suffixes) - sum(row["diff"].values())
        print(json.dumps(row))
        rows.append(row)
        Path("numbers.json").write_text(json.dumps(rows))
if not all(r["same"] for r in rows):
    raise race.Failed("clean outputs differ")
