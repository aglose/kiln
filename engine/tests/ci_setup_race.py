"""The same fresh CI job of Tandoor with the setup as it was and as it is now, on one runner. Only for bench/ci-setup.

    ci_setup_race.py begin SETUP PAIR CACHE | finish SETUP PAIR CACHE | report FOLDER
"""
import json, os, sys, time
from pathlib import Path
from statistics import median
import clean_race as race

NEW = "new"

def begin(setup, pair, cache):
    race.begin("tandoor", pair, cache)
    with open(os.environ["GITHUB_ENV"], "a") as out:
        out.write("TANDOOR_SDK_ARRIVING=\n")

def finish(setup, pair, cache):
    start = json.loads((race.RACE / "begin.json").read_text())[3]
    marks = [("steps", time.time() - start)]
    def mark(name): marks.append((name, time.time() - start - sum(t for _, t in marks)))
    app, case, *_ = race.config()
    if setup == "old":
        # What actions/engine did on main: the engine, then sdkmanager.
        commit, digest = (race.HERE / "ci_actions.pin").read_text().strip().split(":")
        race.run(race.HERE, dict(os.environ), [sys.executable, race.HERE.parent / "install_prebuilt.py", commit, "--sha256", digest, "--to", race.RACE / "tool/tandoor"], "engine")
        mark("engine")
        race.install_sdk([*race.SDK[app], *([race.LINT_SDK] if race.lints(app, case) else [])])
        mark("sdk")
    plain = race.environment
    late = os.environ.get("TANDOOR_SDK_ARRIVING")
    race.environment = lambda tool: dict(plain(tool), **({"TANDOOR_SDK_ARRIVING": late} if late else {}))
    output, stats = race.build("tandoor", False)
    mark("build")
    total = time.time() - start
    race.environment = plain
    race.stop_all()
    if late:
        race.run(race.HERE, dict(os.environ), [sys.executable, race.HERE.parent / "sdk_packages.py", "--finish"], "SDK packages")
    made = race.keep("tandoor", output)
    report = json.loads(output)
    warned = sum("kept native symbols" in json.dumps(w) for w in report.get("warnings", ()))
    stats.update(setup=setup, pair=int(pair), cache=cache, seconds=round(total, 2), parts={k: round(v, 1) for k, v in marks}, unstripped=warned, **made)
    file = Path("metrics.json")
    rows = json.loads(file.read_text()) if file.exists() else dict(app=app, case=case, runner=os.environ["RUNNER_INDEX"], cpu=race.cpu_model(), samples=[])
    rows["samples"].append(stats)
    print(stats, flush=True)
    file.write_text(json.dumps(rows))
    if len({r["result"] for r in rows["samples"]}) > 1:
        raise race.Failed("two builds differ")

def seed():
    """The cache that the default branch leaves for Tandoor: downloads, and what it derives from libraries."""
    race.TOOLS = ("tandoor",)
    race.seed()

def report(folder):
    print("|App|Case|Runner|Cache|Pair|Before s|After s|Change|Before|After|MiB|CPU s|\n|---|---|---|---|---|---:|---:|---:|---|---|---|---|")
    for m in sorted((json.loads(p.read_text()) for p in Path(folder).rglob("metrics.json")), key=lambda m: (m["app"], m["case"], m["runner"])):
        found = {}
        for r in m["samples"]: found.setdefault((r["cache"], r["pair"]), {})[r["setup"]] = r
        for (cache, pair), p in sorted(found.items()):
          for name in p:
            if name == "old" or "old" not in p: continue
            a, b = p["old"], p[name]
            text = lambda r: ", ".join(f"{k} {v}" for k, v in r["parts"].items())
            print(f"|{m['app']}|{m['case']}|{m['runner']} {m['cpu']}|{cache}, {name}|{pair}|{a['seconds']:.1f}|{b['seconds']:.1f}|{100 * (b['seconds'] / a['seconds'] - 1):+.1f}%|{text(a)}|{text(b)}|{a['used_mib']} / {b['used_mib']}|{a['cpu_seconds']} / {b['cpu_seconds']}|")

if __name__ == "__main__":
    try:
        {"begin": begin, "finish": finish, "report": report, "seed": seed}[sys.argv[1]](*sys.argv[2:])
    except race.Failed as error:
        sys.exit(f"Failed: {error}")
