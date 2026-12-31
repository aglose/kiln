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
r = subprocess.run([sys.executable, "-Bu", native.__file__, "make", race.APP, program, module],
                   env=env, cwd=race.APP, capture_output=True, timeout=4200)
for line in r.stdout.decode(errors="replace").splitlines():
    if line.startswith("Matched "):
        print(line)
if r.returncode:
    for line in r.stderr.decode(errors="replace").splitlines():
        if line.startswith(("RuntimeError: debug outputs or warnings differ", "RuntimeError: native D8 did not", "RuntimeError: locked debug build failed")):
            print(line)
    raise race.Failed("D8 build or validation failed")
setup = round(time.monotonic() - start, 2)
print("Build, train and check", setup)
pin = native.sha256(program / "manifest.json")
rows = []
first = None
reports = None
stability = None
race.fresh("gradle")
race.forget_derived()
race.run(race.APP, race.environment("gradle"), race.command("gradle", False), "gradle downloads")
race.stop_all()
for i in range(3):
    order = ("gradle", "baseline", "tandoor")
    for which in order[::-1 if (i + int(os.environ["RUNNER_INDEX"])) % 2 else 1]:
        if which == "gradle":
            race.fresh("gradle")
            race.forget_derived()
            race.settle()
            out, metrics = race.measured(race.APP, race.environment("gradle"), race.command("gradle", True), "gradle")
            race.stop_all()
            race.keep("gradle", out)
            current = race.stability_reports("gradle")
            if stability is None:
                stability = current
            row = dict(round=i+1, engine=which, reports=len(current), analyzer=current == stability, **metrics)
            print(json.dumps(row))
            rows.append(row)
            Path("numbers.json").write_text(json.dumps(rows))
            continue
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
        race.keep("tandoor", result)
        findings = race.stability_reports("tandoor")
        if stability is None:
            stability = findings
        raw = {p.relative_to(race.RACE): native.sha256(p) for p in (race.RACE / "stability").rglob("*") if p.is_file()}
        if reports is None:
            reports = raw
        if len(raw) < len(findings) or not findings:
            raise race.Failed("missing reports")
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
        row = dict(round=i + 1, engine=which, training=setup, analyzer=findings == stability,
                   reports=len(findings), raw_reports=len(raw), exact_reports=raw == reports, files=len(files), native=data.get("nativeD8"),
                   same=current == first, warnings=data["warnings"] == first[1], **metrics)
        if current != first:
            delta = (made - first[0]) + (first[0] - made)
            suffixes = [Path(p).suffix for (p, _) in delta]
            row["diff"] = {s:suffixes.count(s) for s in [".dex", ".apk", ".jar", ".class", ".txt", ".json"]}
            row["other"] = len(suffixes) - sum(row["diff"].values())
        print(json.dumps(row))
        rows.append(row)
        Path("numbers.json").write_text(json.dumps(rows))
    differences = race.check(race.environment("tandoor"))
    if differences:
        raise race.Failed("Gradle comparison differs")
if len(rows) != 9 or not all(r["analyzer"] and r.get("same", True) and r.get("exact_reports", True) for r in rows):
    raise race.Failed("clean outputs or stability reports differ")
