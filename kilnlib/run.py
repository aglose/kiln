"""`kiln run`: one CI job. Bring back the saved setup, skip what the change cannot affect, let Gradle do the rest."""
import fcntl, hashlib, json, os, re, shutil, signal, subprocess, sys, tarfile, threading, time
from pathlib import Path
from .core import INIT, Graph, KilnError, changed_files, decide, git, settings, setup_print


def gradle_version(root):
    f = Path(root) / "gradle/wrapper/gradle-wrapper.properties"
    m = re.search(r"gradle-(\d+)\.(\d+)[^/]*-(?:bin|all)\.zip", f.read_text(errors="replace")) if f.exists() else None
    return (int(m[1]), int(m[2])) if m else (0, 0)


def user_home():
    return Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle")


def default_store(root):
    return Path(os.environ.get("KILN_STORE") or Path.home() / ".cache/kiln" / Path(root).name)


def job_id(args, name=None):
    h = hashlib.sha256("\0".join(args).encode()).hexdigest()[:10]
    return (re.sub(r"[^A-Za-z0-9_.-]", "_", name) + "-" if name else "") + h


def say(msg):
    print("kiln: " + msg, file=sys.stderr, flush=True)


# ---- the saved setup

def _home_parts(home):
    """Names of downloaded modules and prepared jars. A saved setup points at these files, so it is only used where they all exist."""
    out = set()
    mods = home / "caches/modules-2/files-2.1"
    for g in (os.scandir(mods) if mods.is_dir() else []):
        if g.is_dir():
            for m in os.scandir(g.path):
                if m.is_dir():
                    out.update(f"m/{g.name}/{m.name}/{v.name}" for v in os.scandir(m.path))
    for v in (home / "caches").glob("*/transforms"):
        if v.parent.name[:1].isdigit():
            out.update(f"t/{v.parent.name}/{t.name}" for t in os.scandir(v) if len(t.name) == 32)
    return out


def _blank_scripts(root):
    """Build scripts without any code. Gradle (8.14 and 9.9 at least) does not notice when code is added to one later, so Kiln has to."""
    out = []
    for f in (git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.gradle", "*.gradle.kts", ok=True) or "").split("\0"):
        try:
            if f and not re.sub(r"//[^\n]*|/\*.*?\*/", "", (Path(root) / f).read_text(errors="replace"), flags=re.S).strip():
                out.append(f)
        except OSError:
            pass
    return sorted(out)


def save(root, job, store, since):
    root, jdir = Path(root), Path(root) / ".gradle/kiln" / job
    cc = root / ".gradle/configuration-cache"
    if not (cc.is_dir() and (jdir / "graph.json").exists()):
        return "Gradle stored no configuration, so there is nothing to save"
    if not os.environ.get("GRADLE_ENCRYPTION_KEY"):
        return "not saved: set GRADLE_ENCRYPTION_KEY (a secret, the same on every machine; make one with `openssl rand -base64 16`), or no other machine can read it"
    data = json.loads((jdir / "graph.json").read_text(encoding="utf-8"))
    top = Path((git(root, "rev-parse", "--show-toplevel", ok=True) or str(root)).strip())
    keep = [p for p in cc.iterdir() if p.is_file() or any(f.stat().st_mtime >= since for f in p.rglob("*"))] or list(cc.iterdir())  # leave out what other commands stored
    builds = [Path(d) / "build" for b in data["builds"] if b["logic"] for d in (b["projects"].values() or [b["dir"]])]
    for b in data["builds"]:
        if b["logic"] and Path(b["dir"]) / "build" not in builds:
            builds.append(Path(b["dir"]) / "build")
    away = [str(p) for p in builds if p.exists() and os.path.relpath(p, top).startswith("..")]
    if away:
        return f"not saved: the build logic at {away[0]} is outside this repository"
    out = Path(store) / job
    out.mkdir(parents=True, exist_ok=True)
    tmp = out / f"setup.{os.getpid()}.tmp"
    with tarfile.open(tmp, "w", dereference=True) as t:
        for p in [*keep, jdir / "graph.json", *builds]:
            if p.exists():
                t.add(p, arcname=os.path.relpath(p, top))
    meta = dict(format=2, root=str(root), top=str(top), home=str(user_home()), setup=setup_print(root, "HEAD", Graph(data)), blank=_blank_scripts(root), needs=sorted(_home_parts(user_home())))
    (out / "meta.json").write_text(json.dumps(meta))
    shutil.copyfile(jdir / "graph.json", out / "graph.json")
    os.replace(tmp, out / "setup.tar")
    return None


def restore(root, job, store):
    """-> None when restored, otherwise why not."""
    src, root = Path(store) / job, Path(root)
    if (root / ".gradle/configuration-cache").exists() and (root / ".gradle/kiln" / job / "graph.json").exists():
        return "this checkout already has its own"
    try:
        meta = json.loads((src / "meta.json").read_text())
    except (OSError, ValueError):
        return "nothing saved for this job yet"
    if meta.get("format") != 2 or not (src / "setup.tar").exists():
        return "saved by another version of Kiln"
    if not os.environ.get("GRADLE_ENCRYPTION_KEY"):
        return "GRADLE_ENCRYPTION_KEY is not set"
    for what, was, now in (("project", meta["root"], str(root)), ("Gradle user home", meta["home"], str(user_home()))):
        if was != now:
            return f"the {what} was at {was} and is now at {now}; the paths must match"
    filled = sorted(set(meta["blank"]) - set(_blank_scripts(root)))
    if filled:
        return f"{filled[0]} was empty before and is not now, which Gradle would miss"
    gone = set(meta["needs"]) - _home_parts(user_home())
    if gone:
        return f"{len(gone)} of the files it needs are not in the Gradle user home here, such as {sorted(gone)[0]}"
    top = Path(meta["top"])
    with tarfile.open(src / "setup.tar") as t:
        for m in t.getmembers():
            if os.path.isabs(m.name) or ".." in Path(m.name).parts or not (m.isfile() or m.isdir()):
                raise KilnError(f"unexpected entry in the saved setup: {m.name}")
        members = [m for m in t.getmembers() if m.isdir() or not (top / m.name).exists()]  # what is already here stays
        kw = {"filter": "tar"} if hasattr(tarfile, "tar_filter") else {}
        t.extractall(top, members=members, **kw)
    return None


# ---- one run

def _still_fits(root, saved):
    """Gradle reused the saved setup, so it also describes this commit. -> None when that had to be written down, otherwise a note."""
    meta = json.loads((saved / "meta.json").read_text()); now = setup_print(root, "HEAD", Graph.load(saved / "graph.json"))
    if meta["setup"] == now:
        return "already saved"
    meta.update(setup=now, blank=_blank_scripts(root)); (saved / "meta.tmp").write_text(json.dumps(meta)); os.replace(saved / "meta.tmp", saved / "meta.json")
    return None


def graph_fits(root, saved, fork, graph):
    """Does the saved graph describe the commit this change starts from? Only then may Kiln answer without starting Gradle."""
    try:
        was = json.loads((saved / "meta.json").read_text())["setup"]
    except (OSError, ValueError, KeyError):
        return False
    return bool(was and fork) and was == setup_print(root, fork, graph)


def write_skip(jdir, graph, d):
    tmp = jdir / "skip.tmp"
    tmp.write_text("\n".join(t for i, t in enumerate(graph.tasks) if i not in d["run"] and graph.module[i] not in graph.logic_modules), encoding="utf-8")
    os.replace(tmp, jdir / "skip.txt")


def describe(graph, d, files):
    acts = sum(graph.acts); runs = sum(graph.acts[i] for i in d["run"])
    if d["all"]:
        f, why = d["why"][0]
        return f"everything can be affected: {f} ({why})" + (f" and {len(d['why']) - 1} more" if len(d["why"]) > 1 else "")
    return f"{len(files)} changed files reach {len(d['affected'])} modules; {runs} of {acts} tasks needed"


OUTCOME = re.compile(r"^> Task (:\S+)(?: (UP-TO-DATE|FROM-CACHE|NO-SOURCE|SKIPPED|FAILED))?\s*$")


def run(root, args, name=None, base=None, store=None, do_save=False, shadow=False, report=None, retry=False):
    root = Path(root); t0 = time.time()
    if not args:
        raise KilnError("no Gradle tasks given. Put them after --, for example: kiln run --base origin/main -- test")
    job = job_id(args, name); store = Path(store) if store else default_store(root)
    jdir = root / ".gradle/kiln" / job; conf = settings(root); ver = gradle_version(root)
    out = dict(job=job, args=args, gradle=".".join(map(str, ver)))
    if ver < (8, 5):
        raise KilnError(f"Gradle {out['gradle']} is too old; Kiln needs 8.5 or later")
    files = fork = None
    if base:
        files, problem, fork = changed_files(root, base)
        if problem:
            say(f"{problem}, so everything runs")
    jdir.mkdir(parents=True, exist_ok=True)
    lock = open(jdir / "lock", "w")  # held until this function returns
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        raise KilnError("another kiln run of this command is working in this checkout") from None
    for n in ("skip.txt", "pending", "error.txt"):
        (jdir / n).unlink(missing_ok=True)
    here = (root / ".gradle/configuration-cache").exists() and Graph.load(jdir / "graph.json", root)
    graph = here or Graph.load(store / job / "graph.json", root) or Graph.load(jdir / "graph.json", root); d = None

    def choose(g):
        nonlocal d
        d = decide(g, files, conf, root, fork)
        say(describe(g, d, files))
        if not d["all"] and not shadow:
            write_skip(jdir, g, d)
    if graph and files is not None:
        choose(graph)
        if not d["all"] and not d["run"] and not do_save and not shadow and graph_fits(root, store / job, fork, graph):
            say(f"nothing in this job is affected; Gradle not started ({time.time() - t0:.2f} s)")
            out.update(gradle_started=False, seconds=round(time.time() - t0, 2), exit=0); _report(root, out, d, graph, report)
            return 0
    had = (root / ".gradle/configuration-cache").exists()
    try:
        why = "trying without it" if retry else restore(root, job, store)
    except (KilnError, OSError, EOFError, tarfile.TarError) as e:
        why = f"it cannot be read ({e})"
        if not had:
            shutil.rmtree(root / ".gradle/configuration-cache", ignore_errors=True)
    out["restored"] = why is None; out["restore_note"] = why
    say("saved setup restored" if why is None else f"saved setup not used: {why}")
    out["restore_s"] = round(time.time() - t0, 2)
    stamp = _stamp(jdir / "graph.json")
    cmd = ["bash", "./gradlew"] if not os.access(root / "gradlew", os.X_OK) else ["./gradlew"]
    cmd += ["-I", str(INIT), "-Dkiln.job=" + job]
    if ver >= (9, 1) and not do_save and os.environ.get("CI"):
        cmd.append("-Dorg.gradle.configuration-cache.read-only=true")  # a machine that is about to be thrown away need not write it
    (jdir / "running").write_text(str(os.getpid()))
    quiet = sys.stdout.isatty() and not shadow
    lines = []; t1 = time.time()
    p = subprocess.Popen(cmd + args + ([] if quiet or any(a.startswith("--console") for a in args) else ["--console=plain"]), cwd=root, stdout=None if quiet else subprocess.PIPE, stderr=None if quiet else subprocess.STDOUT)
    old = {s: signal.signal(s, lambda n, f: p.send_signal(n)) for s in (signal.SIGTERM, signal.SIGHUP)}
    old[signal.SIGINT] = signal.signal(signal.SIGINT, lambda n, f: None)  # the terminal sends it to Gradle as well
    done = threading.Event()

    def gate():  # Gradle worked the graph out again: choose from the new one before any task starts
        while not done.is_set():
            if (jdir / "pending").exists():
                g = Graph.load(jdir / "graph.json")
                try:
                    if g and files is not None:
                        (jdir / "skip.txt").unlink(missing_ok=True); choose(g)
                    else:
                        (jdir / "skip.txt").unlink(missing_ok=True)
                except Exception as e:  # noqa: BLE001 - whatever goes wrong here, run everything
                    (jdir / "skip.txt").unlink(missing_ok=True); say(f"could not choose ({e}), so everything runs")
                (jdir / "pending").unlink(missing_ok=True)
            done.wait(0.02)
    th = threading.Thread(target=gate, daemon=True); th.start()
    try:
        if not quiet:
            for raw in p.stdout:
                sys.stdout.buffer.write(raw); sys.stdout.buffer.flush(); lines.append(raw.decode(errors="replace").rstrip("\n"))
        code = p.wait()
    finally:
        done.set(); th.join()
        for s, h in old.items():
            signal.signal(s, h)
        for n in ("skip.txt", "pending", "running"):
            (jdir / n).unlink(missing_ok=True)
    text = "\n".join(lines)
    hit = stamp is not None and stamp == _stamp(jdir / "graph.json") and (quiet or "Reusing configuration cache" in text)
    out.update(gradle_started=True, reused=hit, retried=retry, exit=code, gradle_s=round(time.time() - t1, 2))
    m = re.search(r"configuration cache cannot be reused because (.*)", text)
    if m:
        out["miss"] = m[1]; say("Gradle set everything up again because " + m[1])
    wrong = "\n".join(re.findall(r"\* What went wrong:\n(.*?)\n\* Try", text, re.S))  # Gradle's own words, not what a test printed
    if code and out["restored"] and hit and not retry and re.search(r"Could not load the value|ClassNotFoundException|NoClassDefFoundError|" + re.escape(str(user_home() / "caches")) + r"\S*.{0,40}(does not exist|No such file)", wrong):
        say("the saved setup looks broken here; once more without it")
        shutil.rmtree(root / ".gradle/configuration-cache", ignore_errors=True); lock.close()
        return run(root, args, name, base, store, do_save, shadow, report, retry=True)
    if shadow and d and not d["all"]:
        out["shadow"] = check_shadow(Graph.load(jdir / "graph.json"), d, lines)
    if do_save and code == 0:
        try:
            note = _still_fits(root, store / job) if hit and out["restored"] else save(root, job, store, t1 if not hit else 0)
        except (OSError, tarfile.TarError) as e:
            note = f"not saved: {e}"
            for f in (store / job).glob("setup.*.tmp"):
                f.unlink()
        say("setup saved for other machines" if note is None else note); out["save_note"] = note
    out["seconds"] = round(time.time() - t0, 2)
    say(f"{out['seconds']:.1f} s in all; Gradle's setup was " + ("reused" if hit else "worked out from scratch"))
    _report(root, out, d, Graph.load(jdir / "graph.json"), report)
    return code


def check_shadow(graph, d, lines):
    """Everything ran. Would skipping have hidden anything? A task Kiln calls unaffected should not fail, and with a filled build cache should not have to run either."""
    skip = {t for i, t in enumerate(graph.tasks) if i not in d["run"] and graph.acts[i]}
    ran, failed = [], []
    for ln in lines:
        m = OUTCOME.match(ln)
        if m and m[1] in skip:
            (failed if m[2] == "FAILED" else ran if m[2] is None else []).append(m[1])
    if failed:
        say(f"SHADOW: {len(failed)} failed tasks would have been skipped: " + ", ".join(sorted(set(failed))[:5]))
    say(f"shadow: would skip {len(skip)} tasks; {len(set(failed))} of them failed, {len(set(ran))} did work (expected for tasks that are never cached)")
    return dict(would_skip=len(skip), failed=sorted(set(failed)), did_work=sorted(set(ran)))


def _stamp(p):
    try:
        s = p.stat(); return s.st_mtime_ns, s.st_size, s.st_ino
    except OSError:
        return None


def _report(root, out, d, graph, path):
    if d and graph:
        out["tasks"] = sum(graph.acts); out["needed"] = sum(graph.acts[i] for i in d["run"]) if max(d["run"], default=0) < len(graph.tasks) else None
        out["everything_because"] = [list(x) for x in d["why"][:20]]; out["modules_changed"] = d["modules"]
    if path:
        Path(path).write_text(json.dumps(out, indent=1) + "\n")
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as f:
            f.write(f"**Kiln** `{' '.join(out['args'])}`: {out['seconds']} s. " + ("Nothing affected, Gradle not started." if not out.get("gradle_started") else f"Setup {'reused' if out.get('reused') else 'from scratch' + (' because ' + out['miss'] if out.get('miss') else '')}." + (f" {out['needed']} of {out['tasks']} tasks needed." if out.get("needed") is not None else "")) + "\n\n")
