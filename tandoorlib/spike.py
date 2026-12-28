"""`tandoor spike`: measure Tandoor on a throwaway copy of the project, against the same Gradle command without Tandoor."""
import base64, json, os, re, shlex, shutil, statistics, subprocess, sys, time
from pathlib import Path
from . import doctor, run as R
from .core import Graph, TandoorError, git, settings
from .replay import replay


def copy_project(root, dest):
    """A clean checkout of HEAD somewhere else, with the few untracked files a build needs. The original is only read."""
    top = Path(git(root, "rev-parse", "--show-toplevel").strip()); rel = os.path.relpath(root, top)
    if subprocess.run(["git", "clone", "-q", "--local", "--no-tags", str(top), str(dest)], capture_output=True).returncode:
        shutil.rmtree(dest, ignore_errors=True)  # a partial clone cannot be cloned: copy its git folder instead
        common = Path(git(top, "rev-parse", "--path-format=absolute", "--git-common-dir").strip())
        shutil.copytree(common, dest / ".git", symlinks=True, ignore=shutil.ignore_patterns("worktrees", "*.lock", "index", "hooks"))
        subprocess.run(["git", "-C", str(dest), "config", "--unset", "core.worktree"], capture_output=True); git(dest, "config", "core.bare", "false")
    git(dest, "checkout", "-q", "-f", "--detach", git(top, "rev-parse", "HEAD").strip())
    for sm in (git(top, "submodule", "foreach", "--quiet", "--recursive", "echo $displaypath", ok=True) or "").split("\n"):
        if sm:
            for f in git(top / sm, "ls-files", "-z").split("\0"):
                if f and (top / sm / f).is_file():
                    (dest / sm / f).parent.mkdir(parents=True, exist_ok=True); shutil.copy2(top / sm / f, dest / sm / f)
    if (root / "local.properties").exists():
        shutil.copy2(root / "local.properties", dest / rel / "local.properties")
    return dest / rel


def clean(copy):
    top = git(copy, "rev-parse", "--show-toplevel").strip()
    git(top, "checkout", "-q", "-f", "HEAD", "--", ".")
    git(top, "clean", "-q", "-ffdx", "-e", "local.properties")


def pick_file(graph, copy):
    """A source file in a module that a middling number of others depend on."""
    users = {}
    for i, ds in enumerate(graph.deps):
        for d in ds:
            if graph.module[d] != graph.module[i]:
                users.setdefault(graph.module[d], set()).add(graph.module[i])
    dirs = {p: d for d, p, _ in graph.dirs}
    if not users:  # a job whose tasks have no links between modules, such as a linter
        users = {m: set() for m in graph.module}
    for m in (lambda r: r[len(r) // 2:] + r[:len(r) // 2][::-1])(sorted(users, key=lambda m: (len(users[m]), m))):
        for sub in ("src/main", "src/commonMain", "src/androidMain"):
            for f in sorted((Path(copy) / dirs.get(m, "?") / sub).rglob("*.kt")) + sorted((Path(copy) / dirs.get(m, "?") / sub).rglob("*.java")):
                return m, f, len(users[m])
    return None, None, 0


def spike(root, args, out, real=False, keep=False, rounds=2, ref=None):
    out = Path(out).resolve(); work = out / "work"; root = Path(root).resolve()
    if out.exists() and any(out.iterdir()):
        raise TandoorError(f"{out} is not empty")
    if out == root or root in out.parents:
        raise TandoorError("choose a results folder outside the project")
    work.mkdir(parents=True); env = os.environ; env.setdefault("GRADLE_ENCRYPTION_KEY", base64.b64encode(os.urandom(16)).decode()); env.pop("GITHUB_STEP_SUMMARY", None)
    look = doctor.examine(root); print(f"Doctor: {sum(x['level'] in ('stop', 'work', 'check') for x in look['findings'])} things to look at; they are listed in REPORT.md.\n")
    if look["gradle"] != "0.0" and R.gradle_version(root) < (8, 6):
        raise TandoorError("Gradle 8.6 or later is needed to move a setup between machines")
    copy = copy_project(root, work / "p"); store = work / "store"; log = out / "logs"; log.mkdir()
    cmd = [*args] + ([] if real or "--dry-run" in args or "-m" in args else ["--dry-run"]) + ["--no-daemon"]  # a build process of its own each time, as on a new machine; yours is left alone
    plain = list(cmd)
    if not any("configuration-cache" in a for a in args) and not any(x["title"].startswith("Configuration cache on") for x in look["findings"]):
        cmd.append("--configuration-cache")
    times = {}
    def step(key, what, argv, cmd=cmd):
        clean(copy)
        if key.startswith("tandoor_source"):
            with open(edited[1], "a") as f:
                f.write("\n// tandoor spike\n")
        elif key == "tandoor_nothing":
            (copy / "TANDOOR-SPIKE.md").write_text("nothing to build\n")
        t = time.time(); rep = work / "r.json"; rep.unlink(missing_ok=True)
        name = key + (f"-{len(times[key]) + 1}" if key in times else "")
        with open(log / f"{name}.log", "w") as f:
            code = subprocess.run([str(a) for a in argv] + (["--report", str(rep)] if argv[0] != "bash" else []) + (["--", *cmd] if argv[0] != "bash" else cmd), cwd=copy, stdout=f, stderr=subprocess.STDOUT).returncode
        s = round(time.time() - t, 1); r = json.loads(rep.read_text()) if rep.exists() else {}
        print(f"{s:7.1f} s  {what}" + ("" if code == 0 else f"   FAILED, see {log / (name + '.log')}"), flush=True)
        times.setdefault(key, []).append(dict(s=s, exit=code, log=name, reused=r.get("reused"), miss=r.get("miss") or r.get("restore_note"), needed=r.get("needed"), tasks=r.get("tasks")))
        return code
    tandoor = [sys.executable, R.INIT.parent.parent / "tandoor", "run", "--store", store]
    print("Every run starts from a clean checkout with a new build process. " + ("Tasks really run." if real else "Tasks are listed, not run, so this is setup time only."))
    step("warm_up", "Gradle, first time here (downloads and build logic; not counted)", ["bash", "./gradlew"])
    if times["warm_up"][0]["exit"]:
        tail = (log / "warm_up.log").read_text(errors="replace"); m = re.search(r"\* What went wrong:\n(.*?)\n\* Try", tail, re.S)
        print("\nThe command does not work in a clean copy, so there is nothing to measure yet.\n" + (m[1][:1500] if m else tail[-1500:])); _write(out, look, times, None, None, args, real); return 1
    code = step("tandoor_save", "Tandoor on the main branch (saves the setup)", tandoor + ["--save"])
    graph = next((Graph.load(p) for p in store.glob("*/graph.json")), None); edited = pick_file(graph, copy) if graph else (None, None, 0)
    past = None
    if code == 0 and graph:
        for i in range(rounds):
            step("gradle", "Gradle, new machine", ["bash", "./gradlew"], plain)
            if edited[1]:
                step("tandoor_source", f"Tandoor, new machine, one source file changed", tandoor + ["--base", "HEAD"])
        step("tandoor_nothing", "Tandoor, new machine, nothing affected", tandoor + ["--base", "HEAD"])
        clean(copy); past = replay(root, graph, settings(root), 300, ref)
    _write(out, look, times, past, graph, [a for a in cmd if a not in ("--no-daemon", "--dry-run")], real, edited[1] and os.path.relpath(edited[1], copy), sum(p.stat().st_size for p in store.glob("*/*") if p.is_file()), cmd != plain)
    if keep:
        print(f"The copy is kept. To replay other changes: tandoor replay -p {copy} --store {store} --ref BRANCH -- {shlex.join(cmd)}\n")
    else:
        shutil.rmtree(work, ignore_errors=True)
    print((out / "REPORT.md").read_text()); return 0 if past and not any(x["exit"] for v in times.values() for x in v) else 1


def _write(out, look, times, past, graph, args, real, edited=None, size=0, added=False):
    med = lambda k: round(statistics.median(x["s"] for x in times[k]), 1) if k in times else None
    g, k, n = med("gradle"), med("tandoor_source"), med("tandoor_nothing"); o = ["# Tandoor spike", "", f"Command: `{shlex.join(args)}`" + ("" if real else " (setup only, tasks not run)"), f"Gradle {look['gradle']}, {look['build_scripts']} build scripts", ""]
    broken = [a for a in ("tandoor_save", "gradle", "tandoor_source", "tandoor_nothing") if any(x["exit"] for x in times.get(a, []))]
    if broken:
        o += ["FAILED: " + ", ".join(f"see `logs/{x['log']}.log`" for a in broken for x in times[a] if x["exit"]) + ". No times are given, because a run that fails early looks fast."]; g = k = None
    elif g and not k:
        o += [f"Gradle needs {g} s on a new machine and Tandoor {n} s when nothing is affected. No source file was found to edit, so nothing else was measured."]
    elif g and k:
        ok = all(x["reused"] for x in times["tandoor_source"])
        o += ["| New machine | Time |", "|---|---|", f"| Gradle as it is | {g} s |", f"| Tandoor, one source file changed | {k} s |", f"| Tandoor, nothing affected | {n} s |", "", f"The saved setup was {'reused' if ok else 'NOT reused: ' + str(times['tandoor_source'][0]['miss'])}. " + (f"Times are the middle of {len(times['gradle'])} runs." if len(times["gradle"]) > 1 else "Each time is a single run."), f"The edited file was `{edited}`: {times['tandoor_source'][0]['needed']} of {times['tandoor_source'][0]['tasks']} tasks were needed." if times["tandoor_source"][0]["needed"] is not None else f"The edited file was `{edited}`.", f"The saved setup is {size / 1e6:.0f} MB on disk. The CI cache compresses it; the time to fetch it is not included above."] + (["", "**The configuration cache is off in this project.** The Tandoor runs used `--configuration-cache`. Add it to the CI command, on both sides, to get these times."] if added else [])
    else:
        o += ["Not measured. See the logs folder, then the matching recipe."]
    if past:
        c = max(past["changes"], 1); pc = lambda x: round(x * 100 / c); o += ["", f"## The last {past['changes']} changes on {past['ref']}", "", *([f"Only {past['changes']} were found" + (", because this checkout is shallow" if past["shallow"] else "") + ". Too few to rely on.", ""] if past["changes"] < min(past["asked"], 100) else []), "How the setup would have started:", "", f"- {pc(past['nothing'])}% would not have started Gradle at all for this command", f"- {pc(past['setup_reused'])}% would have reused the saved setup", f"- {pc(past['setup_again'])}% touched build files, so Gradle would set itself up again", "", "How much work would have been needed (a separate count of the same changes):", "", f"- {pc(past['everything'])}% everything, {pc(past['part'])}% only some of the tasks, {pc(past['nothing'])}% nothing", f"- On average {round(past['mean_share_of_tasks'] * 100)}% of the tasks were needed." + (" Skipping does next to nothing for this command, which is normal for building one app: almost everything ends up in it. The gain is the setup." if past["mean_share_of_tasks"] > 0.9 else "")]
        if g and k:
            o.append(f"- Average setup over these changes: about {round((past['setup_reused'] * k + past['setup_again'] * g + past['nothing'] * n) / c, 1)} s instead of {g} s")
        if past["why_everything"]:
            o += ["", "On GitHub, files of other workflows do not count, so \"everything\" is a little rarer there." if any(".github/workflows" in a for a, _ in past["why_everything"]) else "", "Most common reasons for \"everything\":", ""] + [f"- {a}: {b}" for a, b in past["why_everything"][:8]]
    o += ["", "## Before relying on it", ""] + ([f"- {x['title']}: {x['fix'] or x['detail']}" + (" (" + ", ".join(x["where"][:3]) + (" and more" if x["count"] > 3 else "") + ")" if x["where"] else "") for x in look["findings"] if x["level"] in ("stop", "work", "check")] or ["- Nothing found."])
    (out / "REPORT.md").write_text("\n".join(o) + "\n")
    (out / "share.json").write_text(json.dumps(dict(gradle=look["gradle"], build_scripts=look["build_scripts"], real=real, tasks=sum(graph.acts) if graph else None, setup_mb=round(size / 1e6), times={a: [dict(s=x["s"], ok=x["exit"] == 0, reused=x["reused"]) for x in b] for a, b in times.items()}, past={a: b for a, b in (past or {}).items() if a != "why_everything"}, findings=[x["title"] for x in look["findings"]]), indent=1) + "\n")
