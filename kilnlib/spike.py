"""`kiln spike`: measure Kiln on a throwaway copy of the project, against the same Gradle command without Kiln."""
import base64, json, os, re, shlex, shutil, statistics, subprocess, sys, time
from pathlib import Path
from . import doctor, run as R
from .core import Graph, KilnError, git, settings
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


def spike(root, args, out, real=False, keep=False, rounds=2):
    out = Path(out).resolve(); work = out / "work"; root = Path(root).resolve()
    if out.exists() and any(out.iterdir()):
        raise KilnError(f"{out} is not empty")
    if out == root or root in out.parents:
        raise KilnError("choose a results folder outside the project")
    work.mkdir(parents=True); env = os.environ; env.setdefault("GRADLE_ENCRYPTION_KEY", base64.b64encode(os.urandom(16)).decode()); env["CI"] = "1"; env.pop("GITHUB_STEP_SUMMARY", None)
    look = doctor.examine(root); print(doctor.text(look) + "\n")
    if look["gradle"] != "0.0" and R.gradle_version(root) < (8, 6):
        raise KilnError("Gradle 8.6 or later is needed to move a setup between machines")
    copy = copy_project(root, work / "p"); store = work / "store"; log = out / "logs"; log.mkdir()
    cmd = [*args] + ([] if real or "--dry-run" in args or "-m" in args else ["--dry-run"]) + ["--no-daemon"]  # a build process of its own each time, as on a new machine; yours is left alone
    if not any("configuration-cache" in a for a in args) and not any(x["title"].startswith("Configuration cache on") for x in look["findings"]):
        cmd.append("--configuration-cache")
    times = {}
    def step(key, what, argv):
        clean(copy)
        if key.startswith("kiln_source"):
            with open(edited[1], "a") as f:
                f.write("\n// kiln spike\n")
        elif key == "kiln_nothing":
            (copy / "KILN-SPIKE.md").write_text("nothing to build\n")
        t = time.time(); rep = work / "r.json"; rep.unlink(missing_ok=True)
        with open(log / f"{key}.log", "w") as f:
            code = subprocess.run([str(a) for a in argv] + (["--report", str(rep)] if argv[0] != "bash" else []) + (["--", *cmd] if argv[0] != "bash" else cmd), cwd=copy, stdout=f, stderr=subprocess.STDOUT).returncode
        s = round(time.time() - t, 1); r = json.loads(rep.read_text()) if rep.exists() else {}
        print(f"{s:7.1f} s  {what}" + ("" if code == 0 else f"   FAILED, see {log / (key + '.log')}"), flush=True)
        times.setdefault(key, []).append(dict(s=s, exit=code, reused=r.get("reused"), miss=r.get("miss") or r.get("restore_note"), needed=r.get("needed"), tasks=r.get("tasks")))
        return code
    kiln = [sys.executable, R.INIT.parent.parent / "kiln", "run", "--store", store]
    print("Every run starts from a clean checkout with a new build process. " + ("Tasks really run." if real else "Tasks are listed, not run, so this is setup time only."))
    step("warm_up", "Gradle, first time here (downloads and build logic; not counted)", ["bash", "./gradlew"])
    if times["warm_up"][0]["exit"]:
        tail = (log / "warm_up.log").read_text(errors="replace"); m = re.search(r"\* What went wrong:\n(.*?)\n\* Try", tail, re.S)
        print("\nThe command does not work in a clean copy, so there is nothing to measure yet.\n" + (m[1][:1500] if m else tail[-1500:])); _write(out, look, times, None, None, args, real); return 1
    code = step("kiln_save", "Kiln on the main branch (saves the setup)", kiln + ["--save"])
    graph = next((Graph.load(p) for p in store.glob("*/graph.json")), None); edited = pick_file(graph, copy) if graph else (None, None, 0)
    past = None
    if code == 0 and graph:
        for i in range(rounds):
            step("gradle", "Gradle, new machine", ["bash", "./gradlew"])
            if edited[1]:
                step("kiln_source", f"Kiln, new machine, one source file changed ({edited[2]} modules use it)", kiln + ["--base", "HEAD"])
        step("kiln_nothing", "Kiln, new machine, nothing affected", kiln + ["--base", "HEAD"])
        clean(copy); past = replay(copy, graph, settings(root), 300)
    _write(out, look, times, past, graph, [a for a in cmd if a not in ("--no-daemon", "--dry-run")], real)
    if not keep:
        shutil.rmtree(work, ignore_errors=True)
    print((out / "REPORT.md").read_text()); return 0 if past and not any(x["exit"] for v in times.values() for x in v) else 1


def _write(out, look, times, past, graph, args, real):
    med = lambda k: round(statistics.median(x["s"] for x in times[k]), 1) if k in times else None
    g, k, n = med("gradle"), med("kiln_source"), med("kiln_nothing"); o = ["# Kiln spike", "", f"Command: `{shlex.join(args)}`" + ("" if real else " (setup only, tasks not run)"), f"Gradle {look['gradle']}, {look['build_scripts']} build scripts", ""]
    broken = [a for a in ("kiln_save", "gradle", "kiln_source", "kiln_nothing") if any(x["exit"] for x in times.get(a, []))]
    if broken:
        o += ["FAILED: " + ", ".join(f"see `logs/{a}.log`" for a in broken) + ". No times are given, because a run that fails early looks fast."]; g = k = None
    elif g and not k:
        o += [f"Gradle needs {g} s on a new machine and Kiln {n} s when nothing is affected. No source file was found to edit, so nothing else was measured."]
    elif g and k:
        ok = all(x["reused"] for x in times["kiln_source"])
        o += ["| New machine | Time |", "|---|---|", f"| Gradle as it is | {g} s |", f"| Kiln, one source file changed | {k} s |", f"| Kiln, nothing affected | {n} s |", "", f"The saved setup was {'reused' if ok else 'NOT reused: ' + str(times['kiln_source'][0]['miss'])}. " + (f"Times are the middle of {len(times['gradle'])} runs." if len(times["gradle"]) > 1 else "Each time is a single run.")]
    else:
        o += ["Not measured. See the logs folder, then the matching recipe."]
    if past:
        c = max(past["changes"], 1); o += ["", f"## The last {c} changes on this branch", "", f"- {past['nothing'] * 100 // c}% would not have started Gradle at all for this command", f"- {past['setup_reused'] * 100 // c}% would have reused the saved setup", f"- {past['setup_again'] * 100 // c}% touched build files, so Gradle would set itself up again", f"- {past['everything'] * 100 // c}% could affect everything; on average {round(past['mean_share_of_tasks'] * 100)}% of the tasks were needed"]
        if g and k:
            o.append(f"- Average setup over these changes: about {round((past['setup_reused'] * k + past['setup_again'] * g + past['nothing'] * n) / c, 1)} s instead of {g} s")
        if past["why_everything"]:
            o += ["", "Most common reasons for \"everything\":", ""] + [f"- {a}: {b}" for a, b in past["why_everything"][:8]]
    o += ["", "## Before relying on it", ""] + ([f"- {x['title']}: {x['fix'] or x['detail']}" for x in look["findings"] if x["level"] in ("stop", "work", "check")] or ["- Nothing found."])
    (out / "REPORT.md").write_text("\n".join(o) + "\n")
    (out / "share.json").write_text(json.dumps(dict(gradle=look["gradle"], build_scripts=look["build_scripts"], real=real, tasks=len(graph.tasks) if graph else None, times={a: [dict(s=x["s"], ok=x["exit"] == 0, reused=x["reused"]) for x in b] for a, b in times.items()}, past={a: b for a, b in (past or {}).items() if a != "why_everything"}, findings=[x["title"] for x in look["findings"]]), indent=1) + "\n")
