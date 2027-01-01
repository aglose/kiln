"""KotlinConf only. Inspect per-module evidence and compare every low edit."""
import hashlib
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import struct
from zipfile import ZipFile
import local_race as race
import local_structure as edits

assert os.environ["APP"] == "kotlinconf"
temp = Path(os.environ["RUNNER_TEMP"])
arm = race.prepare_projects("kotlinconf", temp, True)["main"]
out = Path(arm.env["TANDOOR_OUT"])
failures = []

def names(file, base):
    data = file.read_bytes()
    rows = {}
    while data:
        n, = struct.unpack_from(">H", data)
        key = data[2:n+2].replace(bytes(base), b"@out")
        count, = struct.unpack_from(">i", data, n+2)
        end = n+6+8*max(count,0)
        assert count >= -1 and end <= len(data) and key not in rows, key
        rows[key] = (count, data[n+6:end])
        data = data[end:]
    return rows

def summarize(root, data):
    apk = arm.root / data["apk"]
    assert data["signed"]
    sha = lambda b: hashlib.sha256(b).hexdigest()
    with ZipFile(apk) as z:
        entries = {n: sha(z.read(n)) for n in z.namelist()}
    production = lambda f: not any(part.endswith("@test") for part in f.relative_to(root).parts)
    classes = {str(f.relative_to(root)): sha(f.read_bytes()) for f in root.glob("debug/**/kotlin/**/*.class") if production(f)}
    lookups = {(str(f.relative_to(root)), key): value for f in root.glob("debug/**/names") if f.is_file() and production(f)
               for key,value in names(f, root).items()}
    assert entries and classes and lookups
    ordered = [json.dumps(n, sort_keys=True).replace(str(root), '@out') for n in data["warnings"]]
    messages = Counter(ordered)
    print("summary", sha(apk.read_bytes()), len(classes), len(lookups), len(ordered), len(messages))
    return dict(apk={sha(apk.read_bytes()):1}, entries=entries, classes=classes, lookups=lookups, warnings=messages, order={i:sha(w.encode()) for i,w in enumerate(ordered)})

def compare(case, warm):
    clean = temp / "copy-out"
    env = dict(arm.env, TANDOOR_CACHE="off", TANDOOR_OUT=str(clean))
    args = race.command(arm.project, "main", "project", False, True)
    output, _ = race.run(arm.root, env, args + ["--once"])
    full = summarize(clean, json.loads(output))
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
    shutil.rmtree(clean)

arm.warm()
try:
    arm.build("restart", 1)
    arm.edits.change("app-body", 51)
    arm.build("warm", 1)
    arm.build("unchanged", 1, same="warm")
    for case in edits.CASES:
        arm.edits.structure.change(case, 1)
        print("edit", case)
        output, timing = race.run(arm.root, arm.env, race.command(arm.project, "main", "project", False, True))
        data = json.loads(output)
        assert data["ok"] and data["signed"]
        race.check_marker(arm.root / data["apk"], edits.marker(case, 1), r"classes\d*\.dex")
        print(timing)
        for s in data["steps"]:
            if "kotlin" in s["step"] or "dex" in s["step"]: print(str(s)[:540])
        report = json.loads((out / "why.json").read_bytes())
        for group in report["modules"].values():
            for v in group:
                if "fanout" in v:
                    print("fanout", v["step"], v["fanout"])
                p = v.get("lookup_prediction")
                if p and "sources" not in p:
                    print(v["step"], "prediction unavailable", p)
                elif p: print(v["step"], v["ran"], v["why"], p["sources"], len(p["directReaders"]), p["directReaders"][:3], len(p["unknown"]), p["unknown"][:12])
        if case.startswith(("middle-statements", "low-", "compose-")):
            compare(case, summarize(out, data))
finally:
    arm.stop()
assert not failures, failures
