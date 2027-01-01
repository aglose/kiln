"""KotlinConf only. Inspect per-module evidence and compare every low edit."""
import hashlib
from collections import Counter
from contextlib import redirect_stdout
import json
import os
from pathlib import Path
import shutil
import struct
from zipfile import ZipFile
import local_race as race
import local_structure as edits

assert os.environ["APP"] == "kotlinconf"
assert os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
temp = Path(os.environ["RUNNER_TEMP"])
arms = race.prepare_projects("kotlinconf", temp, True)
tools = ("main", "candidate")
failures = []

def names(file, base, project):
    data = file.read_bytes()
    rows = {}
    while data:
        n, = struct.unpack_from(">H", data)
        key = data[2:n+2].replace(bytes(base), b"@out").replace(bytes(project), b"@project")
        count, = struct.unpack_from(">i", data, n+2)
        end = n+6+8*max(count,0)
        assert count >= -1 and end <= len(data) and key not in rows, key
        rows[key] = (count, data[n+6:end])
        data = data[end:]
    return rows

def summarize(arm, root, data):
    apk = arm.root / data["apk"]
    assert data["signed"]
    sha = lambda b: hashlib.sha256(b).hexdigest()
    with ZipFile(apk) as z:
        entries = {n: sha(z.read(n)) for n in z.namelist()}
    production = lambda f: not any(part.endswith("@test") for part in f.relative_to(root).parts)
    classes = {str(f.relative_to(root)): sha(f.read_bytes()) for f in root.glob("debug/**/kotlin/**/*.class") if production(f)}
    lookups = {(str(f.relative_to(root)), key): value for f in root.glob("debug/**/names") if f.is_file() and production(f)
               for key,value in names(f, root, arm.root).items()}
    assert entries and classes and lookups
    normalize = lambda n: json.dumps(n, sort_keys=True).replace(str(root), '@out').replace(str(arm.root), '@project').replace(arm.env["TANDOOR_STORE"], '@store')
    ordered = list(map(normalize, data["warnings"]))
    messages = Counter(ordered)
    print("summary", sha(apk.read_bytes()), len(classes), len(lookups), len(ordered), len(messages))
    return dict(apk={sha(apk.read_bytes()):1}, entries=entries, classes=classes, lookups=lookups, warnings=messages, order={i:sha(w.encode()) for i,w in enumerate(ordered)})

def compare(case, warm, full):
    for label, a in warm.items():
        b = full[label]
        diff = sorted(k for k in a.keys() | b.keys() if a.get(k) != b.get(k))
        print(case, label, len(diff), [str(n)[:220] for n in diff[:10]])
        if label == "lookups" and diff:
            for key in diff[:6]:
                x, y = a.get(key, (-2,b"")), b.get(key, (-2,b""))
                words = lambda pair: {pair[1][i:i+8].hex() for i in range(0, len(pair[1]), 8)}
                print("lookup diff", str(key)[:200], x[0], y[0], sorted(words(x)-words(y))[:8], sorted(words(y)-words(x))[:8])
        if label == "warnings" and diff:
            import difflib
            aa, bb = sorted(a.keys() - b.keys()), sorted(b.keys() - a.keys())
            print("warning counts", sum(a.values()),sum(b.values()),"symmetric differences", len(aa), len(bb))
            for x,y in zip(aa[:2], bb[:2]):
                print(list(difflib.unified_diff(json.loads(x)["message"].splitlines(),json.loads(y)["message"].splitlines(), lineterm=""))[:30])
        if diff: failures.append((case,label))

def hot(arm):
    return summarize(arm, Path(arm.env["TANDOOR_OUT"]), arm.result)

def files(arm):
    e = arm.edits.structure
    return {f:f.read_bytes() for f in [e.preview, *e.files.values()]}

def apply(snapshot):
    for f, data in snapshot.items():
        if data != f.read_bytes():
            f.write_bytes(data)

# Use the structural race's Gradle settings and cold daemon boundaries.
arms["gradle"].warm()
trials = race.tune(arms["gradle"])
if arms["gradle"].setting == "project":
    arms.pop("gradle-project")
for name in ("gradle-project", "gradle-ic"):
    if name in arms:
        for subdir in ("wrapper/dists", "caches/modules-2"):
            src = Path(arms["gradle"].env["GRADLE_USER_HOME"]) / subdir
            if src.is_dir():
                shutil.copytree(src, Path(arms[name].env["GRADLE_USER_HOME"]) / subdir)
        arms[name].warm()

# Count actual compiler and registrar definitions in a separate untimed session.
for tool in tools:
    arm = arms[tool]
    arm.env["TANDOOR_JAVA_OPTIONS"] = f"-Xlog:class+load=info:file={temp}/loads-{tool}-%p.log"
    try:
        arm.build("prime", 0, offline=False)
        initial = hot(arm)
        if tool == "main":
            first = initial
        else:
            compare("prime", first, initial)
        for level, n in (("app", 91), ("app", 92), ("low", 91), ("low", 0), ("app", 0)):
            arm.edits.change(level+"-body", n)
            arm.build("trace", n, marker=f"local_{level}_{n}_body")
        compare("trace undo", initial, hot(arm))
    finally:
        arm.stop()
    arm.env.pop("TANDOOR_JAVA_OPTIONS")
    for p in temp.glob(f"loads-{tool}-*.log"):
        data = p.read_bytes()
        print("class definitions", tool, p.name, "compiler", data.count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:"),
              "Metro", data.count(b"dev.zacsweers.metro.compiler.MetroCompilerPluginRegistrar source:"))
        p.unlink()
    arm.warm()

tools = race.columns([arms])
samples = []
for rev in range(1,6):
    session, saved, results = {}, {}, {}
    for tool in race.order(rev-1,0,tools):
        arm = arms[tool]
        if tool.startswith("gradle"):
            session[tool] = arm.session(rev, structural=True)
            continue
        arm.hashes.clear()
        results[tool] = {}
        row = session[tool] = {}
        try:
            arm.build("restart",rev)
            arm.edits.change("app-body",50+rev)
            arm.build("warm",rev,marker=f"local_app_{50+rev}_body")
            arm.build("unchanged",rev,same="warm")
            for case in edits.CASES:
                arm.edits.structure.change(case,rev)
                row[case] = arm.build(case,rev,marker=edits.marker(case,rev))
                results[tool][case] = hot(arm)
                steps = [s for s in arm.result["steps"] if s["step"].endswith(" kotlin")]
                print("Kotlin work",tool,case,steps)
                if case.startswith("low-"):
                    print("compiled core alone", [s["step"] for s in steps] == [":core kotlin"])
                    if rev == 1:
                        report = json.loads((Path(arm.env["TANDOOR_OUT"]) / "why.json").read_text())
                        print("shared decision",report["modules"][":app:shared"])
                if tool=="main" and (case==edits.CASES[-1] or (rev==1 and case.startswith(("middle-statements","low-","compose-")))):
                    saved[case] = files(arm)
        finally:
            arm.stop()
    for case in edits.CASES:
        compare(case, results["main"][case], results["candidate"][case])
    samples.append(session)
    Path("loader.json").write_text(json.dumps(dict(samples=samples, tuning=trials,
        setting=arms["gradle"].setting),indent=2))
    # Off timer, replay snapshots against independent cache-off builds.
    arm = arms["main"]
    for case, snapshot in saved.items():
        apply(snapshot)
        arm.build("clean",rev,clean=True)
        clean = temp / f"clean-{rev}"
        compare("clean "+case,results["main"][case],summarize(arm,clean,arm.result))
        shutil.rmtree(clean)
    assert not failures, failures
with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
    with redirect_stdout(summary):
        race.report(samples, "kotlinconf")
from statistics import median
for case in samples[0]["main"]:
    values=[[session[t][case]["seconds"] for session in samples] for t in tools]
    print(case, [median(v) for v in values], values)
