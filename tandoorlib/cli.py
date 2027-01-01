import argparse, json, os, shlex, subprocess, sys, time
from .core import HOME, Graph, TandoorError, changed_files, decide, find_root, settings
from . import doctor, run as R
from .deps import reach, snapshot, unused, why as why_dep
from .replay import replay
from .spike import spike


def main():
    if sys.argv[1:2] == ["benchmark"]:
        import runpy
        return runpy.run_path(str(HOME / "engine/benchmark.py"))["main"](sys.argv[2:])
    argv = sys.argv[1:]; rest = []
    if "--" in argv:
        i = argv.index("--"); argv, rest = argv[:i], argv[i + 1:]
    ap = argparse.ArgumentParser(prog="tandoor", description="Less waiting for Gradle's setup. Gradle still does the building, and no project file is changed.")
    sub = ap.add_subparsers(dest="cmd", required=True)
    def cmd(name, help):
        p = sub.add_parser(name, help=help, description=help); p.add_argument("-p", "--project", default=".", help="the Gradle project (default: here)"); return p
    def job(p):
        p.add_argument("--job", help="a name for this job"); p.add_argument("--store", help="folder that travels between machines (default: $TANDOOR_STORE or ~/.cache/tandoor/PROJECT)"); p.add_argument("--tasks", help="the Gradle command as one string, instead of after --")
    p = cmd("run", "run a Gradle command: reuse the saved setup, skip what the change cannot affect. Example: tandoor run --base origin/main -- test"); job(p)
    p.add_argument("--base", help="compare with this branch or commit, and skip what is not affected"); p.add_argument("--save", action="store_true", help="save the setup for other machines (on the main branch)")
    p.add_argument("--shadow", action="store_true", help="run everything, and report whether skipping would have hidden anything"); p.add_argument("--report", help="write a JSON report here")
    p = cmd("prepare", "save the setup of a command without doing its work: for a command that only pull requests run. Example: tandoor prepare --job unit -- compileDebugUnitTestSources"); job(p)
    p.add_argument("--report", help="write a JSON report here"); p.add_argument("--axiom-compile", metavar="TASKS", help="the compile-tasks of axiom's action, mode pr: prepares the exact command that action runs"); p.add_argument("--axiom-export", metavar="TASKS", default="axiomExportClasspath", help="its export-tasks"); p.add_argument("--axiom-gradle-args", metavar="ARGS", default="", help="its gradle-args")
    p = cmd("affected", "say whether a job is affected, without starting Gradle. Example: tandoor affected --base origin/main -- test"); job(p)
    p.add_argument("--base", required=True); p.add_argument("--json", action="store_true"); p.add_argument("--github", metavar="NAME", help="write NAME=true or NAME=false to $GITHUB_OUTPUT")
    p = cmd("doctor", "look at the build files and CI files, and list what slows setup down or blocks Tandoor. Changes nothing, starts no Gradle"); p.add_argument("--json", action="store_true")
    p = cmd("spike", "measure Tandoor on a throwaway copy, against the same command without it. Example: tandoor spike -- :app:assembleDebug")
    p.add_argument("--out", help="new folder for the results (default: ~/tandoor-results/TIME)"); p.add_argument("--real", action="store_true", help="really run the tasks instead of only setting up"); p.add_argument("--rounds", type=int, default=2); p.add_argument("--keep", action="store_true", help="keep the copy"); p.add_argument("--ref", help="branch whose past changes are replayed (default: the main branch)")
    p = cmd("replay", "how often would Tandoor have helped in the last changes? Reads git and a saved task graph"); job(p); p.add_argument("--count", type=int, default=300); p.add_argument("--ref", help="branch (default: the main branch)"); p.add_argument("--json", action="store_true")
    p = cmd("deps", "answer dependency questions from a snapshot; Gradle runs only after a build file changed"); p.add_argument("question", nargs="*", help="nothing: overview | users X | why A B | unused [MODULE]"); p.add_argument("--fresh", action="store_true")
    if argv[:1] == ["try"]:  # the build that stays open, for the edit loop; it has its own options
        return os.spawnv(os.P_WAIT, sys.executable, [sys.executable, str(HOME / "hold/tandoor-try.py"), *argv[1:], *(["--", *rest] if rest else [])])
    sub.add_parser("benchmark", help="compare Tandoor engine and Gradle builds on disposable Android checkouts")
    sub.add_parser("try", help="measure a build that stays open while you edit. Example: tandoor try PROJECT :app:assembleDebug")
    a = ap.parse_args(argv)
    if getattr(a, "tasks", None):
        rest = shlex.split(a.tasks) + rest
    try:
        root = find_root(a.project)
        if a.cmd == "run":
            return R.run(root, rest, a.job, a.base, a.store, a.save, a.shadow, a.report)
        if a.cmd == "prepare":
            return R.run(root, axiom_command(root, a) if a.axiom_compile else rest, a.job, store=a.store, report=a.report, prepare=True)
        if a.cmd == "affected":
            return affected(root, a, rest)
        if a.cmd == "doctor":
            r = doctor.examine(root); print(json.dumps(r, indent=1) if a.json else doctor.text(r)); return 0
        if a.cmd == "spike":
            if not rest:
                raise TandoorError("give the Gradle command after --, for example: tandoor spike -- :app:assembleDebug")
            return spike(root, rest, a.out or os.path.expanduser(time.strftime("~/tandoor-results/spike-%Y%m%d-%H%M%S")), a.real, a.keep, a.rounds, a.ref)
        if a.cmd == "replay":
            jid = R.job_id(rest, a.job); g = load(root, a, jid)
            if not g:
                raise TandoorError("no saved task graph for this command yet; run it once with `tandoor run --save`")
            r = replay(root, g, settings(root, a.job), a.count, a.ref); print(json.dumps(r, indent=1)); return 0
        if a.cmd == "deps":
            return deps(root, a, rest)
    except TandoorError as e:
        print("tandoor: " + str(e), file=sys.stderr); return 2


def axiom_command(root, a):
    """What aglose/axiom's action, mode pr, hands to its gradle-command, in the same order. If a release changes that, the saved setup is not found and Gradle sets up normally."""
    def path(what):
        r = subprocess.run(["axiom", "path", what], capture_output=True, text=True)
        if r.returncode:
            raise TandoorError("axiom is not on the PATH; run its action with `mode: install` first")
        return r.stdout.strip()
    ws = os.path.realpath(os.environ.get("GITHUB_WORKSPACE") or root); (R.Path(ws) / ".axiom").mkdir(exist_ok=True)
    return ["-I", path("build-status-init"), f"-Daxiom.buildStatus={ws}/.axiom/build-status.txt", *a.axiom_gradle_args.split(), *a.axiom_compile.split(), "-I", path("export-init"), f"-Daxiom.manifest={ws}/.axiom/classpaths.tsv", *a.axiom_export.split()]


def load(root, a, jid):
    return Graph.load((R.Path(a.store) if a.store else R.default_store(root)) / jid / "graph.json", root) or Graph.load(root / ".gradle/tandoor" / jid / "graph.json", root)


def affected(root, a, rest):
    t = time.time(); jid = R.job_id(rest, a.job); g = load(root, a, jid)
    files, why, fork = changed_files(root, a.base); d = None
    if g and files is not None:
        d = decide(g, files, settings(root, a.job), root, fork); text = R.describe(g, d, files)
    else:
        text = "everything can be affected: " + (why or "no saved task graph for this job yet; run it once with `tandoor run --save`")
    yes = d is None or d["all"] or bool(d["run"])
    if not yes and not R.graph_fits(root, (R.Path(a.store) if a.store else R.default_store(root)) / jid, fork, g, rest):
        yes, d, text = True, None, "the build has changed since the task graph was saved, so only Gradle can tell"
    if a.github:
        with open(os.environ["GITHUB_OUTPUT"], "a") as f:
            f.write(f"{a.github}={'true' if yes else 'false'}\n")
    if a.json:
        print(json.dumps(dict(affected=yes, all=d is None or d["all"], modules=(d or {}).get("affected", []), tasks=[t for i, t in enumerate(g.tasks) if i in d["run"] and g.acts[i]] if d else None, why=text)))
    else:
        print(("affected: " if yes else "not affected: ") + text + f" ({(time.time() - t) * 1000:.0f} ms)")
    return 0


def deps(root, a, rest):
    t = time.time(); mods, ran = snapshot(root, rest, a.fresh); t1 = time.time(); q = a.question; code = 0
    if not q:
        users = {m: reach(mods, m, back=True) for m in mods}; top = sorted(users, key=lambda m: -len(users[m]))[:10]
        print(f"{len(mods)} modules, {sum(len(v['deps']) for v in mods.values())} links between them, {len({e for v in mods.values() for e in v['ext']})} outside libraries\nA change in these reaches the most modules:")
        for m in top:
            print(f"  {len(users[m]):5}  {m}")
    elif q[0] == "users" and len(q) == 2:
        direct = sorted(m for m, v in mods.items() if q[1] in v["deps"] or q[1] in v["ext"])
        if q[1] not in mods and not direct:
            raise TandoorError(f"nothing uses {q[1]}, and it is not a module here")
        print(f"named directly by {len(direct)} modules" + (f", reaches {len(reach(mods, q[1], back=True))}" if q[1] in mods else "")); print("\n".join("  " + m for m in direct))
    elif q[0] == "why" and len(q) == 3:
        w = why_dep(mods, q[1], q[2]); print(" -> ".join(w) if w else f"{q[1]} does not depend on {q[2]}"); code = 0 if w else 1
    elif q[0] == "unused" and len(q) <= 2:
        r = unused(mods, q[1] if len(q) == 2 else None); print(f"{len(r)} dependencies whose code is never mentioned (a hint from reading the sources; check before removing):")
        for m, d, note in r:
            print(f"  {m} -> {d}" + (f"   ({note})" if note else ""))
    else:
        raise TandoorError("ask one of: tandoor deps | deps users X | deps why A B | deps unused [MODULE]")
    print(f"({'Gradle described the build in %.1f s, then ' % (t1 - t) if ran else 'snapshot checked in %.2f s, then ' % (t1 - t)}{time.time() - t1:.2f} s)", file=sys.stderr); return code
