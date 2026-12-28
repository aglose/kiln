"""`tandoor run`: one CI job. Bring back the saved setup, skip what the change cannot affect, let Gradle do the rest."""
import fcntl, fnmatch, hashlib, json, os, re, shutil, signal, subprocess, sys, tarfile, threading, time
from pathlib import Path
from . import warm as W
from .home import arrive
from .core import INIT, Graph, TandoorError, changed_files, decide, git, settings, setup_print


STARTED = []


def started():
    """Has Gradle been started in this process?"""
    return bool(STARTED)


def gradle_version(root):
    f = Path(root) / "gradle/wrapper/gradle-wrapper.properties"
    m = re.search(r"gradle-(\d+)\.(\d+)[^/]*-(?:bin|all)\.zip", f.read_text(errors="replace")) if f.exists() else None
    return (int(m[1]), int(m[2])) if m else (0, 0)


def user_home():
    return Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle")


def default_store(root):
    fetch = os.environ.get("TANDOOR_FETCH")
    if fetch and not _arrived(fetch):
        return Path(fetch + ".none")  # the other folder may still be filled while it is read
    if fetch and os.environ.get("TANDOOR_PUBLISH"):
        try:
            os.replace(os.environ["TANDOOR_PUBLISH"], os.environ["TANDOOR_STORE"])  # as action.sh does when it has not to wait. Works only onto an empty folder
        except (OSError, KeyError):
            pass
    return Path(os.environ.get("TANDOOR_STORE") or Path.home() / ".cache/tandoor" / Path(root).name)


def _arrived(lock, limit=120):
    """The CI step fetches the saved setup in the background (scripts/fetch.js). It holds this lock until it is done, or dead."""
    t = time.time()
    try:
        end = os.stat(lock + ".started").st_mtime + limit  # from its start, so that not every command waits as long again
        with open(lock) as f:
            while True:
                try:
                    fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB); break
                except BlockingIOError:
                    if time.time() > end:
                        say(f"the saved setup has not arrived after {limit} s"); return False
                    time.sleep(0.01)
    except OSError:
        pass  # nothing is being fetched here
    if time.time() - t > 0.1:
        say(f"waited {time.time() - t:.1f} s for the saved setup to arrive")
    return True


def job_id(args, name=None):
    h = hashlib.sha256("\0".join(args).encode()).hexdigest()[:10]
    return (re.sub(r"[^A-Za-z0-9_.-]", "_", name) + "-" if name else "") + h


def init_print(root, args):
    """Contents of the init scripts on the command line. They can change without a trace in git, for example when another tool writes them."""
    h, take = hashlib.sha256(), False
    for a in args:
        f = a if take else a.split("=", 1)[1] if a.startswith("--init-script=") else a[2:] if a.startswith("-I") and len(a) > 2 else None
        take = a in ("-I", "--init-script")
        if f:
            try:
                h.update(hashlib.sha256((Path(root) / f).read_bytes()).digest())
            except OSError:
                h.update(b"missing")
    return h.hexdigest()


def build_env(hide):
    """The environment Gradle gets. `hide` holds patterns for variables the build does not need; "!NAME" keeps one that a pattern would hide."""
    keep = [p[1:] for p in hide if p.startswith("!")]; hide = ["_", "OLDPWD", "SHLVL", "TANDOOR_FETCH"] + [p for p in hide if not p.startswith("!")]  # the first three are the shell's own, and the last differs on every machine
    m = lambda k, ps: any(fnmatch.fnmatchcase(k, p) for p in ps)
    return {k: v for k, v in os.environ.items() if not m(k, hide) or m(k, keep)}


def safe_list(args):
    """A command line without the values of its properties, which can be secret, in every way Gradle lets them be written."""
    return re.sub(r"((?:^|\0)(?:-[PD]|--(?:project|system)-prop)(?:=|\0)?[^=\0]+=)[^\0]*", r"\1...", "\0".join(args)).split("\0")


def safe_args(args):
    return " ".join(safe_list(args))


def say(msg):
    print("tandoor: " + msg, file=sys.stderr, flush=True)


# ---- the saved setup

def _home_parts(home, modules=None, versions=None):
    """Names of downloaded modules and prepared jars, optionally limited to the saved setup."""
    out = set()
    mods = home / "caches/modules-2/files-2.1"
    # Match exact names from the parent directories even on case-insensitive volumes.
    if (modules is None or modules) and mods.is_dir():
        with os.scandir(mods) as groups:
            for g in groups:
                if (modules is None or g.name in modules) and g.is_dir():
                    with os.scandir(g.path) as artifacts:
                        for m in artifacts:
                            if (modules is None or m.name in modules[g.name]) and m.is_dir():
                                out.update(f"m/{g.name}/{m.name}/{v}" for v in os.listdir(m.path))
    caches = home / "caches"
    if (versions is None or versions) and caches.is_dir():
        # A */transforms glob can enumerate every version before we filter it.
        for version in caches.iterdir():
            if not version.name[:1].isdigit() or (versions is not None and version.name not in versions):
                continue
            transforms = version / "transforms"
            if transforms.is_dir():
                out.update(f"t/{version.name}/{t}" for t in os.listdir(transforms) if len(t) == 32)
    return out


def _missing_home_parts(home, needs):
    """Skip cache directories unrelated to the saved command's Gradle home."""
    modules, versions = {}, set()
    for item in needs:
        parts = item.split("/")
        if len(parts) == 4 and parts[0] == "m":
            modules.setdefault(parts[1], set()).add(parts[2])
        elif len(parts) == 3 and parts[0] == "t":
            versions.add(parts[1])
    try:
        return set(needs) - _home_parts(home, modules, versions)
    except OSError:
        return set(needs)


_COMMENTS = re.compile(r"//[^\n]*|/\*.*?\*/", re.S)


def _is_blank_script(path):
    try:
        return not _COMMENTS.sub("", path.read_text(errors="replace")).strip()
    except OSError:
        return False


def _blank_scripts(root, only=None):
    """Gradle may miss code added to an empty script. On restore, only previously blank scripts matter."""
    if only is not None and not only:
        return []
    # Ask git for the same names on save and restore. A removed or newly
    # ignored file must invalidate the setup even when it still exists.
    names = git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard",
                "--", "*.gradle", "*.gradle.kts", ok=True) or ""
    return sorted(f for f in names.split("\0") if f and (only is None or f in only)
                  and _is_blank_script(Path(root) / f))


def _filled_blank_scripts(root, blank):
    saved = set(blank)
    return sorted(saved.difference(_blank_scripts(root, saved)))


def _empty_folders(root, until):
    """Empty folders that plugins made while Gradle set itself up, before `until`. Git does not carry them, and Gradle sees when one is gone (the baseline profile plugin makes such folders). What a task made is not among them."""
    out = []; skip = {"build", ".gradle", ".kotlin", ".git", "node_modules"}
    for top in (git(root, "ls-files", "-z", "--others", "--directory", ok=True) or "").split("\0"):
        if top.endswith("/") and not skip & set(top.split("/")):
            for d, ds, fs in os.walk(Path(root) / top):
                ds[:] = [x for x in ds if x not in skip]
                if not ds and not fs and not os.listdir(d) and os.stat(d).st_mtime <= until:
                    out.append(os.path.relpath(d, root))
    return sorted(out)


def _stored(jdir, cc, since):
    """The configuration cache entries of this job alone. What other commands stored may hold passwords that a pull request must not get."""
    lst = jdir / "entries.txt"
    if since and jdir.is_dir():  # the build may have deleted it
        lst.write_text("\n".join(str(p.relative_to(cc)) for p in cc.rglob("*") if p.is_file() and (p.parent == cc or p.stat().st_mtime >= since)) if cc.is_dir() else "")
    return [cc / n for n in lst.read_text().split("\n") if n and (cc / n).is_file()] if lst.exists() else []


def save(root, job, store, args, start=None):
    root, jdir = Path(root), Path(root) / ".gradle/tandoor" / job
    cc = root / ".gradle/configuration-cache"
    if not (cc.is_dir() and (jdir / "graph.json").exists()):
        return "Gradle stored no configuration, so there is nothing to save"
    if not os.environ.get("GRADLE_ENCRYPTION_KEY"):
        return "not saved: set GRADLE_ENCRYPTION_KEY (a secret, the same on every machine; make one with `openssl rand -base64 16`), or no other machine can read it"
    data = json.loads((jdir / "graph.json").read_text(encoding="utf-8"))
    top = Path((git(root, "rev-parse", "--show-toplevel", ok=True) or str(root)).strip())
    keep = _stored(jdir, cc, 0)
    if not any(p.name == "entry.bin" for p in keep):
        return "not saved: Gradle reused a configuration that Tandoor did not see being stored. Save from a clean checkout"
    if len({p.parent for p in keep if p.name == "entry.bin"}) > 1 or len({p.parent for p in keep if p.parent != cc and p.name != "candidates.bin"}) > 1:
        return "not saved: another Gradle command stored its setup in this checkout at the same time"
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
    meta = dict(format=3, command=safe_args(args), inits=init_print(root, args), start=start, made=(jdir / "graph.json").stat().st_mtime_ns, size=tmp.stat().st_size, root=str(root), top=str(top), home=str(user_home()), setup=setup_print(root, "HEAD", Graph(data)), blank=_blank_scripts(root), empty=_empty_folders(root, (jdir / "graph.json").stat().st_mtime), needs=sorted(_home_parts(user_home())))
    (out / "meta.json").write_text(json.dumps(meta))
    shutil.copyfile(jdir / "graph.json", out / "graph.json")
    os.replace(tmp, out / "setup.tar")
    return None


def restore(root, job, store):
    """-> None when restored, otherwise why not."""
    src, root = Path(store) / job, Path(root)
    if (root / ".gradle/configuration-cache").exists() and (root / ".gradle/tandoor" / job / "graph.json").exists():
        return "this checkout already has its own"
    try:
        meta = json.loads((src / "meta.json").read_text())
    except (OSError, ValueError):
        near = [p for p in Path(store).glob(re.sub(r"[0-9a-f]{10}$", "*", job) + "/meta.json")] if len(job) > 10 else []
        for p in near[:1]:
            try:
                return "a setup fits one exact command line, and the one saved for this job is another: " + json.loads(p.read_text())["command"]
            except (OSError, ValueError, KeyError):
                pass
        return "nothing saved for this job yet"
    if meta.get("format") != 3 or not (src / "setup.tar").exists():
        return "saved by another version of Tandoor"
    if meta.get("size") not in (None, (src / "setup.tar").stat().st_size):
        return "it is damaged"
    if not os.environ.get("GRADLE_ENCRYPTION_KEY"):
        return "GRADLE_ENCRYPTION_KEY is not set"
    for what, was, now in (("project", meta["root"], str(root)), ("Gradle user home", meta["home"], str(user_home()))):
        if was != now:
            return f"the {what} was at {was} and is now at {now}; the paths must match"
    filled = _filled_blank_scripts(root, meta["blank"])
    if filled:
        return f"{filled[0]} was empty before and is not now, which Gradle would miss"
    gone = _missing_home_parts(user_home(), meta["needs"])
    if gone:
        return f"{len(gone)} of the files it needs are not in the Gradle user home here, such as {sorted(gone)[0]}"
    top = Path(meta["top"])
    with tarfile.open(src / "setup.tar") as t:
        for m in t.getmembers():
            if os.path.isabs(m.name) or ".." in Path(m.name).parts or not (m.isfile() or m.isdir()):
                raise TandoorError(f"unexpected entry in the saved setup: {m.name}")
        members = [m for m in t.getmembers() if m.isdir() or not (top / m.name).exists()]  # what is already here stays
        kw = {"filter": "tar"} if hasattr(tarfile, "tar_filter") else {}
        t.extractall(top, members=members, **kw)
    for d in meta.get("empty", []):
        if not os.path.isabs(d) and ".." not in d.split("/") and Path(os.path.realpath(root / d)).is_relative_to(os.path.realpath(root)):
            (root / d).mkdir(parents=True, exist_ok=True)
    return None


# ---- one run

def _still_fits(root, saved, args):
    """Gradle reused the saved setup, so it also describes this commit. -> None when that had to be written down, otherwise a note."""
    meta = json.loads((saved / "meta.json").read_text()); now = setup_print(root, "HEAD", Graph.load(saved / "graph.json"))
    os.utime(saved / "meta.json")
    if (meta["setup"], meta["inits"]) == (now, init_print(root, args)):
        return "already saved"
    meta.update(setup=now, inits=init_print(root, args), blank=_blank_scripts(root)); (saved / "meta.tmp").write_text(json.dumps(meta)); os.replace(saved / "meta.tmp", saved / "meta.json")
    return None


def graph_fits(root, saved, fork, graph, args):
    """Does the saved graph describe the commit this change starts from? Only then may Tandoor answer without starting Gradle."""
    try:
        meta = json.loads((saved / "meta.json").read_text()); was = meta["setup"]
        if meta["inits"] != init_print(root, args):
            return False
    except (OSError, ValueError, KeyError):
        return False
    return bool(was and fork) and was == setup_print(root, fork, graph)


def init_changed(root, saved, args):
    """Is an init script on the command line another one than when the setup was saved?"""
    try:
        return json.loads((saved / "meta.json").read_text())["inits"] != init_print(root, args)
    except (OSError, ValueError, KeyError):
        return False


def publish(store):
    """Put the store where the CI cache picks it up at the end of the job, without commands nobody has used for two weeks."""
    to = os.environ.get("TANDOOR_PUBLISH")
    if not to:
        return
    to = Path(to); to.mkdir(parents=True, exist_ok=True); new = [m.parent for m in Path(store).glob("*/meta.json") if time.time() - m.stat().st_mtime < 14 * 86400]
    try:
        for p in new:
            shutil.rmtree(to / (p.name + ".tmp"), ignore_errors=True); shutil.copytree(p, to / (p.name + ".tmp"))
        for p in list(to.iterdir()):  # only when all of the new is there
            if not p.name.endswith(".tmp"):
                shutil.rmtree(p) if p.is_dir() and not p.is_symlink() else p.unlink()
        for p in new:
            os.replace(to / (p.name + ".tmp"), to / p.name)
    finally:
        for p in to.glob("*.tmp"):
            shutil.rmtree(p, ignore_errors=True)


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


def run(root, args, name=None, base=None, store=None, do_save=False, shadow=False, report=None, retry=False, prepare=False):
    """`prepare`: save the setup of a command without doing its work."""
    root = Path(root); t0 = time.time()
    if not args:
        raise TandoorError("no Gradle tasks given. Put them after --, for example: tandoor run --base origin/main -- test")
    arrive(say, user_home()); job = job_id(args, name); store = Path(store) if store else default_store(root)
    jdir = root / ".gradle/tandoor" / job; conf = settings(root, name); ver = gradle_version(root)
    out = dict(job=job, args=args, gradle=".".join(map(str, ver)))
    if ver < (8, 5):
        raise TandoorError(f"Gradle {out['gradle']} is too old; Tandoor needs 8.5 or later")
    files = fork = None
    if base:
        files, problem, fork = changed_files(root, base)
        if problem:
            say(f"{problem}, so everything runs")
        elif init_changed(root, store / job, args):
            files = None; say("an init script on the command line has changed, so everything runs")
    if prepare:
        do_save, shadow, files = True, False, None
    jdir.mkdir(parents=True, exist_ok=True)
    lock = open(jdir / "lock", "w")  # held until this function returns
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        raise TandoorError("another tandoor run of this command is working in this checkout") from None
    busy = open(root / ".gradle/tandoor/lock", "w")  # every run shares this one; warming up needs it alone, because it moves things out of the way
    try:
        fcntl.flock(busy, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except OSError:
        say("waiting: another command is warming up a Gradle in this checkout"); fcntl.flock(busy, fcntl.LOCK_SH)
    W.erase(jdir / "warm")
    _put_back(root, jdir)  # a warm-up that was killed may have moved something away
    for n in ("skip.txt", "pending", "error.txt", "ran", "warming"):
        (jdir / n).unlink(missing_ok=True)
    cc, aside = root / ".gradle/configuration-cache", jdir / "aside"
    def back():
        if aside.exists():
            for p in aside.iterdir():
                if not (cc / p.name).exists():
                    cc.mkdir(exist_ok=True); os.replace(p, cc / p.name)
            shutil.rmtree(aside, ignore_errors=True)
    back(); old = {}; warm = []; warmth = os.environ.get("TANDOOR_WARM") == "true" or conf.get("warm") is True  # a run that was killed may have left it
    if prepare or warmth:
        old = {s: signal.signal(s, lambda n, f: sys.exit(128 + n)) for s in (signal.SIGTERM, signal.SIGHUP)}
    try:
        if prepare and cc.exists():  # what this checkout stored so far, perhaps with the main branch's passwords, waits elsewhere
            os.replace(cc, aside); (jdir / "graph.json").unlink(missing_ok=True)
        return _run(root, args, name, base, store, do_save, shadow, report, retry, prepare, t0, job, jdir, conf, ver, out, files, fork, lock, busy, warm, warmth)
    finally:
        back()
        for u in warm:
            u.close()
        busy.close()
        for s, h in old.items():
            signal.signal(s, h)


def _run(root, args, name, base, store, do_save, shadow, report, retry, prepare, t0, job, jdir, conf, ver, out, files, fork, lock, busy, warm, warmth):
    here = (root / ".gradle/configuration-cache").exists() and Graph.load(jdir / "graph.json", root)
    stored = Graph.load(store / job / "graph.json", root); graph = here or stored or Graph.load(jdir / "graph.json", root); d = None

    def choose(g):
        nonlocal d
        d = decide(g, files, conf, root, fork)
        say(describe(g, d, files))
        if not d["all"] and not shadow:
            write_skip(jdir, g, d)
    nothing = lambda g: write_skip(jdir, g, dict(run=()))
    if graph and prepare:
        nothing(graph)
    if graph and files is not None:
        # only the graph that came with the saved setup is known to describe the commit this change starts from; one left here may be another branch's
        q = decide(stored, files, conf, root, fork) if stored and not do_save and not shadow and graph_fits(root, store / job, fork, stored, args) else None
        if not q or q["all"] or q["run"]:
            choose(graph)
        else:
            d, graph = q, stored; say(describe(graph, d, files))
            say(f"nothing in this job is affected; Gradle not started ({time.time() - t0:.2f} s)")
            out.update(gradle_started=False, seconds=round(time.time() - t0, 2), exit=0); _report(root, out, d, graph, report)
            return 0
    quiet = sys.stdout.isatty() and not shadow
    env = build_env(conf.get("hide-env", []) + os.environ.get("TANDOOR_HIDE_ENV", "").split()); look = _console(args); plain = not quiet and look is None
    if warmth and not quiet and look not in (None, "plain"):
        warmth = False; say("no warm Gradle with --console=" + look)
    warmth = warmth and bool(os.environ.get("GRADLE_ENCRYPTION_KEY")); begun = jdir / "start"  # how the Gradle was started that wrote graph.json, which holds its Java options
    start = json.dumps(W.start_print(root, user_home(), env)) if warmth and do_save else None
    if start is None or not begun.exists() or begun.read_text() != start:  # Gradle would reuse the setup, but a warm Gradle made from it would still have the old options
        begun.unlink(missing_ok=True)
        if start and (root / ".gradle/configuration-cache").exists():
            say("Gradle's setup in this checkout was made without `warm`, or by a Gradle that was started in another way: it is made again"); shutil.rmtree(root / ".gradle/configuration-cache"); (jdir / "graph.json").unlink(missing_ok=True)
    had = (root / ".gradle/configuration-cache").exists()
    if warmth and not (had or retry or do_save or quiet) and (store / job / "warm.json").exists():
        warm.append(W.Unpack(store / job, root, user_home(), env))  # goes on beside what follows
    try:
        why = "trying without it" if retry else "the Gradle version, or the way it is started, has changed" if start and _other_start(store / job, start) else restore(root, job, store)
    except (TandoorError, OSError, EOFError, tarfile.TarError) as e:
        why = f"it cannot be read ({e})"
        if not had:
            shutil.rmtree(root / ".gradle/configuration-cache", ignore_errors=True)
    out["restored"] = why is None; out["restore_note"] = why
    say("saved setup restored" if why is None else f"saved setup not used: {why}")
    out["restore_s"] = round(time.time() - t0, 2)
    stamp = _stamp(jdir / "graph.json")
    cmd = ["bash", "./gradlew"] if not os.access(root / "gradlew", os.X_OK) else ["./gradlew"]
    cmd += ["-I", str(INIT), "-Dtandoor.job=" + job]
    cmd.append("-Dorg.gradle.configuration-cache.entries-per-key=1")  # graph.json describes one stored setup, so there must not be two to choose from
    throwaway = ver >= (9, 1) and not do_save and bool(os.environ.get("CI")); before = (jdir / "graph.json").read_bytes() if (jdir / "graph.json").exists() else None
    if throwaway:
        cmd.append("-Dorg.gradle.configuration-cache.read-only=true")  # a machine that is about to be thrown away need not write it
    if start:
        begun.write_text(start)
    (jdir / "running").write_text(str(os.getpid())); clean = _untracked(root) if warmth and do_save else None
    lines, errs = [], []; t1 = time.time(); full = cmd + args + (["--console=plain"] if plain else [])
    first = warm[0].command(jdir, full[full.index("-I"):], env) if warm and out["restored"] else None
    out["warm"] = bool(first)
    if warm and not first:
        say("the warm Gradle is not used: " + (warm[0].why or "it goes with the saved setup")); threading.Thread(target=warm[0].close).start()  # it takes memory
    launch = lambda c: subprocess.Popen(c, cwd=root, stdout=None if quiet else subprocess.PIPE, stderr=None if quiet else subprocess.PIPE, env=W.clean(env) if c is first else env)
    STARTED.append(1); p = launch(first or full); told = []
    old = {s: signal.signal(s, lambda n, f: (told.append(n), p.send_signal(n))) for s in (signal.SIGTERM, signal.SIGHUP)}
    old[signal.SIGINT] = signal.signal(signal.SIGINT, lambda n, f: told.append(n))  # the terminal sends it to Gradle as well
    done = threading.Event()

    def gate():  # Gradle worked the graph out again: choose from the new one before any task starts
        while not done.is_set():
            if first and warm[0].dir and warm[0].up(jdir):
                warm[0].wipe()
            if (jdir / "pending").exists():
                g = Graph.load(jdir / "graph.json")
                try:
                    if g and prepare:
                        nothing(g)
                    elif g and files is not None:
                        (jdir / "skip.txt").unlink(missing_ok=True); choose(g)
                    else:
                        (jdir / "skip.txt").unlink(missing_ok=True)
                except Exception as e:  # noqa: BLE001 - whatever goes wrong here, run everything
                    (jdir / "skip.txt").unlink(missing_ok=True); say(f"could not choose ({e}), so everything runs")
                (jdir / "pending").unlink(missing_ok=True)
            done.wait(0.02)
    def copy(src, dst, keep):  # the two outputs stay apart, so a script can still read a value from the first
        for raw in src:
            if first and b": warp: " in raw[:40]:  # what the JDK says about bringing a process back
                continue
            dst.buffer.write(raw); dst.buffer.flush(); keep.append(raw.decode(errors="replace").rstrip("\n"))
    th = threading.Thread(target=gate, daemon=True); th.start()
    def follow():
        if not quiet:
            er = threading.Thread(target=copy, args=(p.stderr, sys.stderr, errs), daemon=True); er.start(); copy(p.stdout, sys.stdout, lines); er.join()
        return p.wait()
    try:
        code = follow()
        if first and code and not told and not (jdir / "ran").exists() and not (code == 1 and warm[0].up(jdir)):  # no task has run, and it is not Gradle saying that the build failed
            say(f"the warm Gradle did not come back ({code}); Gradle starts the normal way"); first = None; out["warm"] = False; warm[0].close(); lines.clear(); errs.clear(); p = launch(full); code = follow()
    finally:
        done.set(); th.join()
        for s, h in old.items():
            signal.signal(s, h)
        for n in ("skip.txt", "pending", "running", "ran"):
            (jdir / n).unlink(missing_ok=True)
    text = "\n".join(lines + errs)
    hit = stamp is not None and stamp == _stamp(jdir / "graph.json") and "Calculating task graph" not in text
    out.update(gradle_started=True, reused=hit, retried=retry, exit=code, gradle_s=round(time.time() - t1, 2))
    m = re.search(r"configuration cache cannot be reused because (.*)", text)
    if m:
        out["miss"] = m[1]; say("Gradle set everything up again because " + m[1])
    wrong = "\n".join(re.findall(r"\* What went wrong:\n(.*?)\n\* Try", text, re.S))  # Gradle's own words, not what a test printed
    if code and out["restored"] and hit and not retry and re.search(r"Could not load the value|ClassNotFoundException|NoClassDefFoundError|" + re.escape(str(user_home() / "caches")) + r"\S*.{0,40}(does not exist|No such file)", wrong):
        say("the saved setup looks broken here; once more without it")
        shutil.rmtree(root / ".gradle/configuration-cache", ignore_errors=True); lock.close()
        return run(root, args, name, base, store, do_save, shadow, report, True, prepare)
    if shadow and d and not d["all"]:
        out["shadow"] = check_shadow(Graph.load(jdir / "graph.json"), d, lines)
    if not hit and not throwaway:
        _stored(jdir, root / ".gradle/configuration-cache", t1)
    if do_save and code == 0:
        try:
            kept = hit and (out["restored"] or bool(start) and _same(store / job, jdir)); stale = (not kept or not warmth or not W.fits(store / job, root, user_home(), env)) and W.drop(store / job)  # a warm Gradle goes with one setup, and with a wish to have one
            note = _still_fits(root, store / job, args) if kept else save(root, job, store, args, start)
            if stale and note == "already saved":
                note = None
            if note is None:
                publish(store)
        except Exception as e:  # noqa: BLE001 - the build is over, and this may not change its result
            note = f"not saved: {e}"
            for f in (store / job).glob("setup.*.tmp"):
                f.unlink()
        say("setup saved for other machines" if note is None else note); out["save_note"] = note
    out["seconds"] = round(time.time() - t0, 2)
    say(f"{out['seconds']:.1f} s in all; Gradle's setup was " + ("reused" if hit else "worked out from scratch"))
    _report(root, out, d, Graph.load(jdir / "graph.json"), report)
    if do_save and warmth and code == 0 and out.get("save_note", "") in (None, "already saved") and not told:  # the job's own work is done and written down by now
        if _warm_up(root, job, jdir, store, args, env, clean, busy, out):
            try:
                publish(store); out["save_note"] = None
            except Exception as e:  # noqa: BLE001
                say(f"not saved: {e}")
        _report(root, out, d, Graph.load(jdir / "graph.json"), report, False)
    if throwaway and not hit:  # Gradle worked out another graph and did not keep the setup that goes with it
        if before is None:
            (jdir / "graph.json").unlink(missing_ok=True)
        else:
            (jdir / "graph.json").write_bytes(before)
    return code


def _untracked(root):
    """What lies in the checkout and is not in git, whole folders as one."""
    return set((git(root, "ls-files", "-z", "--others", "--directory", ok=True) or "").split("\0")) - {""}


def _console(args):
    """What the command line says about --console, or None."""
    said = None
    for a, b in zip(args, [*args[1:], ""]):
        said = a.split("=", 1)[1] if a.startswith("--console=") else b if a == "--console" else said
    return said


def _other_start(saved, start):
    """Was the setup saved by a Gradle that was started in another way?"""
    try:
        return json.loads((saved / "meta.json").read_text()).get("start") != start
    except (OSError, ValueError):
        return False


def _same(saved, jdir):
    """Is what this checkout has what was saved last?"""
    try:
        return json.loads((saved / "meta.json").read_text()).get("made") == (jdir / "graph.json").stat().st_mtime_ns
    except (OSError, ValueError):
        return False


def _put_back(root, jdir):
    put = jdir / "made"
    try:
        moved = json.loads((put / "list.json").read_text())
    except (OSError, ValueError):
        return
    for i, f in moved.items():
        to = Path(root) / f
        if os.path.lexists(put / i):
            if to.is_dir() and not to.is_symlink():
                shutil.rmtree(to)  # made while warming up
            elif os.path.lexists(to):
                to.unlink()
            to.parent.mkdir(parents=True, exist_ok=True); os.replace(put / i, to)
    shutil.rmtree(put)


def _warm_up(root, job, jdir, store, args, env, clean, busy, out):
    """Save a warm Gradle next to the setup. -> is there a new one? The build is over: nothing here may change its result, and no task may run."""
    if (store / job / "warm.json").exists():
        return False
    try:
        fcntl.flock(busy, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        fcntl.flock(busy, fcntl.LOCK_SH); out["warm_note"] = "another command is working in this checkout"; say("no warm Gradle was saved: " + out["warm_note"])
        return False
    t = time.time(); data = json.loads((jdir / "graph.json").read_text(encoding="utf-8")); logic = [os.path.relpath(b["dir"], root) + "/" for b in data["builds"] if b["logic"]]; stopped = []

    def stop(n, f):  # once: what follows is putting things back
        if not stopped:
            stopped.append(n); raise TandoorError("it was stopped")
    old = {s: signal.signal(s, stop) for s in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT)}
    try:
        needed = [os.path.realpath(p) for p in (user_home(), store, data.get("home"), *map(os.environ.get, ("TANDOOR_PUBLISH", "RUNNER_TEMP", "TANDOOR_WARM_DIR", "ANDROID_HOME", "ANDROID_USER_HOME", "JAVA_HOME"))) if p]
        apart = lambda f: not any(os.path.commonpath((os.path.realpath(root / f), n)) in (os.path.realpath(root / f), n) for n in needed)
        own = {".gradle/" + p.name for p in (root / ".gradle").iterdir() if p.name not in ("tandoor", "configuration-cache")}
        away = [f for f in sorted((_untracked(root) - clean) | own) if (f in own or not f.startswith((".gradle/", *logic))) and apart(f)]
        put = jdir / "made"; put.mkdir(); (put / "list.json").write_text(json.dumps({str(i): f.rstrip("/") for i, f in enumerate(away)}))
        for i, f in enumerate(away):  # what the build has made waits elsewhere, so that the checkout looks as new as it does on another machine
            os.replace(root / f, put / str(i))
        (jdir / "warming").write_text("")
        why = W.save(root, jdir, store / job, data, ["-I", str(INIT), "-Dtandoor.job=" + job, "-Dorg.gradle.configuration-cache.entries-per-key=1", "-Dorg.gradle.configuration-cache.read-only=true", *args, *([] if _console(args) else ["--console=plain"])], env, user_home())
    except Exception as e:  # noqa: BLE001 - the setup itself is saved, and works without it
        why = str(e) or type(e).__name__
    finally:
        stopped.append(0)
        try:
            _put_back(root, jdir)
        except OSError as e:
            say(f"some of what the build made is still in {jdir / 'made'} ({e})")
        for n in ("warming", "pending", "running"):
            (jdir / n).unlink(missing_ok=True)
        for s, h in old.items():
            signal.signal(s, h)
    out["warm_s"] = round(time.time() - t, 1); out["warm_note"] = why
    say(f"a warm Gradle was saved as well ({out['warm_s']:.0f} s)" if why is None else "no warm Gradle was saved: " + why)
    return why is None


def check_shadow(graph, d, lines):
    """Everything ran. Would skipping have hidden anything? A task Tandoor calls unaffected should not fail, and with a filled build cache should not have to run either."""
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


def _report(root, out, d, graph, path, summary=True):
    out["affected"], out["skipped"] = True, []
    if d and graph and not d["all"] and "shadow" not in out:  # what later steps may look for and not find: the tasks that were asked for, as far as they were skipped
        used = {x for ds in graph.deps for x in ds}; named = {a for a in out["args"] if not a.startswith("-")}
        out["affected"] = bool(d["run"]); out["skipped"] = [t for i, t in enumerate(graph.tasks) if i not in d["run"] and (i not in used or t in named or t.rsplit(":", 1)[-1] in named)]
    if d and graph:
        out["tasks"] = sum(graph.acts); out["needed"] = sum(graph.acts[i] for i in d["run"]) if max(d["run"], default=0) < len(graph.tasks) else None
        out["everything_because"] = [list(x) for x in d["why"][:20]]; out["modules_changed"] = d["modules"]
    try:
        if path:
            Path(path).parent.mkdir(parents=True, exist_ok=True); Path(path).write_text(json.dumps(dict(out, args=safe_list(out["args"])), indent=1) + "\n")
    except OSError as e:
        say(f"the report could not be written ({e})")
    if not summary:
        return
    try:
        with open(os.environ.get("GITHUB_STEP_SUMMARY") or os.devnull, "a") as f:
            f.write(f"**Tandoor** `{safe_args(out['args'])}`: {out['seconds']} s. " + ("Nothing affected, Gradle not started." if not out.get("gradle_started") else f"Setup {'reused' if out.get('reused') else 'from scratch' + (' because ' + out['miss'] if out.get('miss') else '')}." + (f" {out['needed']} of {out['tasks']} tasks needed." if out.get("needed") is not None else "")) + "\n\n")
    except OSError as e:
        say(f"the summary could not be written ({e})")
