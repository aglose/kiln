"""What changed, and which tasks that can affect. No Gradle here: it reads the task graph Gradle wrote down earlier."""
import fnmatch, hashlib, json, os, re, subprocess
from pathlib import Path

HOME = Path(__file__).resolve().parent.parent
INIT = HOME / "gradle" / "tandoor.init.gradle"

# Files outside every module that cannot change what a build does. Everything else outside a module means "run everything".
HARMLESS = ["*.md", "LICENSE*", "NOTICE*", "AUTHORS*", "CODEOWNERS", ".gitignore", ".gitattributes", ".github/*.md", ".github/ISSUE_TEMPLATE/*", ".github/CODEOWNERS", "docs/*", "fastlane/metadata/*", ".greenlight/*", ".idea/*", ".vscode/*"]
# A module's own build script normally describes only that module. One that reaches into others means "run everything".
REACHES_OUT = re.compile(r"\b(subprojects|allprojects|gradle\.(projectsEvaluated|taskGraph|beforeProject|afterProject)|configure\s*\(\s*(subprojects|allprojects))\b")


# Tests written with these look through the source of every module, without telling Gradle.
READS_ALL = {"com.lemonappdev:konsist"}
# Tasks a plugin adds to the root project that read none of the project's files.
IDLE_ROOT_TASKS = {"checkKotlinGradlePluginConfigurationErrors"}


# Tasks another tool uses to read what every module compiled to. A module that was skipped looks to that tool as if its code had been deleted.
READ_BY_OTHERS = {"axiomExportClasspath", "axiomPrepareTests"}


class TandoorError(Exception):
    pass


SETUP = re.compile(r"(^|/)(buildSrc/|gradle/wrapper/|gradlew$|gradle\.properties$|[^/]*\.gradle(\.kts)?$|[^/]*\.versions\.toml$)")


def is_setup(f, graph):
    """A file Gradle reads while it sets the build up."""
    return bool(SETUP.search(f)) or any(f.startswith(d + "/") for d in graph.logic if d != ".")


def git(root, *args, ok=False):
    r = subprocess.run(["git", "-C", str(root), "-c", "core.quotepath=off", *args], capture_output=True, text=True, errors="surrogateescape")
    if r.returncode and not ok:
        raise TandoorError("git " + " ".join(args) + " failed: " + (r.stderr.strip() or r.stdout.strip()))
    return None if r.returncode else r.stdout


def find_root(start):
    p = Path(start).resolve()
    for d in [p, *p.parents]:
        if (d / "gradlew").exists() and any((d / n).exists() for n in ("settings.gradle", "settings.gradle.kts")):
            return d
    raise TandoorError(f"no Gradle project (gradlew and settings.gradle) in {p} or above it")


def settings(root, job=None):
    """tandoor.json. What it says under "jobs" for this job is added to what holds for all."""
    f = Path(root) / "tandoor.json"
    try:
        conf = json.loads(f.read_text()) if f.exists() else {}
    except ValueError as e:
        raise TandoorError(f"{f} is not valid JSON: {e}")
    jobs = conf.pop("jobs", {}) if isinstance(conf, dict) else None
    own = jobs.get(job, {}) if isinstance(jobs, dict) else None
    if not isinstance(own, dict):
        raise TandoorError(f'{f}: the file, "jobs" and each job in it must be objects')
    bad = [k for k, v in [*conf.items(), *own.items()] if k not in ("ignore", "everything", "always", "keep", "hide-env") or not (isinstance(v, list) and all(isinstance(x, str) for x in v))]
    if bad:
        raise TandoorError(f"{f}: {bad[0]} is not known or not a list of texts")
    for k, v in own.items():
        conf[k] = conf.get(k, []) + v
    return conf


def changed_files(root, base):
    """Paths relative to the Gradle root that differ from where this branch left `base`, plus uncommitted and new files. None when git cannot tell. -> files, problem, the commit compared with"""
    if git(root, "rev-parse", "--verify", "-q", base + "^{commit}", ok=True) is None:
        return None, f"git does not know '{base}' here (a shallow checkout?)", None
    fork = git(root, "merge-base", base, "HEAD", ok=True)
    if not fork:
        return None, f"git cannot find where this branch left '{base}' (a shallow checkout?)", None
    top = Path(git(root, "rev-parse", "--show-toplevel").strip())
    # --no-renames: a file moved between modules must count for both. Submodules show up as one changed path, outside or inside a module.
    names = git(root, "diff", "--name-only", "--no-renames", "-z", fork.strip()) + git(top, "ls-files", "--others", "--exclude-standard", "-z")
    return sorted({os.path.relpath(top / n, root) for n in names.split("\0") if n}), None, fork.strip()


class Graph:
    """The task graph of one job."""
    def __init__(self, data):
        self.root = data["root"]
        self.tasks = [t[0] for t in data["tasks"]]
        self.module = [t[1] for t in data["tasks"]]
        self.acts = [t[2] for t in data["tasks"]]
        self.deps = [t[3] for t in data["tasks"]]
        self.after = [t[4] for t in data["tasks"]]  # finalizers
        self.logic, self.dirs = [], []
        self.libs, self.logic_libs = {}, set()
        self.logic_modules, self.scripts = set(), {}
        rel = lambda d: os.path.relpath(d, self.root)
        for b in data["builds"]:
            self.logic_libs.update(b["classpath"])
            if b["logic"]:
                self.logic.append(rel(b["dir"]))
                self.logic_modules.update(b["projects"])
                self.logic_libs.update(x for v in b["libs"].values() for x in v)
            else:
                self.dirs += [(rel(d), p, rel(b["dir"])) for p, d in b["projects"].items()]
                self.libs.update(b["libs"])
                self.scripts.update({rel(f): p for p, f in b["scripts"].items()})
        self.dirs.sort(key=lambda x: -len(x[0]))

    @staticmethod
    def load(path, root=None):
        try:
            d = json.loads(Path(path).read_text(encoding="utf-8"))
            return Graph(d) if d.get("format") == 5 and (root is None or d["root"] == str(root)) else None
        except (OSError, ValueError, KeyError):
            return None

    def owner(self, f):
        """The module a file belongs to: the one with the deepest folder around it. None for a file only the root folder of a build contains."""
        for d, p, top in self.dirs:
            if d == top:
                continue
            if f.startswith(d + "/"):
                return p, d
        for d, p, top in self.dirs:
            if d == top and (d == "." or f.startswith(d + "/")) and (f if d == "." else f[len(d) + 1:]).startswith("src/"):
                return p, d
        return None, None


def _match(f, patterns):
    return any(fnmatch.fnmatch(f, p) for p in patterns)


def _catalog(text):
    """A version catalogue as {alias: (module, version)} plus plugins and leftover versions. None when it is not understood."""
    try:
        import tomllib
    except ImportError:  # Python before 3.11
        return None
    try:
        t = tomllib.loads(text)
    except ValueError:
        return None
    versions = t.get("versions", {}); used = set(); out = {}
    def version(v):
        if isinstance(v, dict) and "ref" in v:
            used.add(v["ref"]); return json.dumps(versions.get(v["ref"]), sort_keys=True)
        return json.dumps(v, sort_keys=True)
    for a, e in t.get("libraries", {}).items():
        if isinstance(e, str):
            g, n, v = (e.split(":") + ["", ""])[:3]; out[a] = (f"{g}:{n}", v)
        else:
            out[a] = (e.get("module") or f"{e.get('group')}:{e.get('name')}", version(e.get("version")))
    plugins = {a: (e if isinstance(e, str) else [e.get("id"), version(e.get("version"))]) for a, e in t.get("plugins", {}).items()}
    return dict(libs=out, plugins=plugins, versions=versions, bundles=t.get("bundles", {}), used=used, rest={k: v for k, v in t.items() if k not in ("versions", "libraries", "plugins", "bundles")})


def _texts(root, f, fork, at=None):
    """A file before and after the change. None where there is none."""
    old = git(root, "show", f"{fork}:./{f}", ok=True) if fork else None
    if at:
        return old, git(root, "show", f"{at}:./{f}", ok=True)
    try:
        return old, (Path(root) / f).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return old, None


def setup_print(root, commit, graph):
    """A fingerprint of everything Gradle reads to set the build up, at a commit. Equal prints mean a saved task graph still describes that commit."""
    tree = git(root, "ls-tree", "-r", "-z", "--full-tree", commit, ok=True)
    if tree is None:
        return None
    h = hashlib.sha256(); pre = (git(root, "rev-parse", "--show-prefix", ok=True) or "").strip()  # the project may be a folder of the repository, and its build logic elsewhere in it
    logic = tuple(os.path.normpath(os.path.join(pre, d)) + "/" for d in graph.logic if d != ".")
    for ln in tree.split("\0"):
        p = ln.split("\t", 1)[-1]
        if "\t" in ln and (p.startswith(logic) or is_setup(p, graph)):
            h.update(ln.encode(errors="surrogateescape") + b"\0")
    return h.hexdigest()


def catalog_change(root, f, fork, graph, at=None):
    """Which outside libraries a change to a version catalogue touches -> (set, None), or (None, why it can reach everything)."""
    old, new = _texts(root, f, fork, at)
    if old is None or new is None:
        return None, "versions; one side of the change is not available"
    a, b = _catalog(old), _catalog(new)
    if a is None or b is None:
        return None, "versions; reading them needs Python 3.11 or later"
    if a["plugins"] != b["plugins"]:
        return None, "the version of a Gradle plugin"
    if a["rest"] != b["rest"]:
        return None, "versions"
    libs = {m for k in a["libs"].keys() | b["libs"].keys() if a["libs"].get(k) != b["libs"].get(k) for m in (a["libs"].get(k), b["libs"].get(k)) if m}
    libs = {m[0] for m in libs}
    for k in a["bundles"].keys() | b["bundles"].keys():
        if a["bundles"].get(k) != b["bundles"].get(k):
            libs |= {c["libs"][x][0] for c in (a, b) for x in c["bundles"].get(k, []) if x in c["libs"]}
    if libs & graph.logic_libs:
        return None, "a library the build logic uses: " + sorted(libs & graph.logic_libs)[0]
    keys = [k for k in a["versions"].keys() | b["versions"].keys() if a["versions"].get(k) != b["versions"].get(k)]
    for k in keys:  # a version that scripts read directly, such as an SDK level or a tool's version
        part = re.sub(r"[-_.]", "[-_.]", re.escape(k).replace("\\-", "-").replace("\\.", "."))
        hits = git(root, "grep", "-lE", r"versions\s*\.\s*" + part + r"([^A-Za-z0-9_-]|$)|(findVersion|getVersion|version)\(\s*[\"']" + part + r"[\"']", "--", "*.gradle", "*.gradle.kts", "*.kt", "*.java", "*.groovy", ok=True)
        if hits and hits.strip():
            return None, f"version '{k}', which {hits.split()[0]} reads directly"
        if k not in a["used"] and k not in b["used"]:
            return None, f"version '{k}', which no library uses, so something reads it in another way"
    known = graph.logic_libs.union(*graph.libs.values())
    if libs - known:
        return None, "a library no module names: " + sorted(libs - known)[0]
    return libs, None


def decide(graph, files, conf, root, fork=None, at=None):
    """`fork` is the commit to compare with and `at` a past commit to look at instead of the files on disk. -> dict(all=bool, why=[..], modules=[..], run=set(indexes)). `files` changed; anything not understood means everything."""
    ignore, always, keep = conf.get("ignore", []), conf.get("everything", []), conf.get("keep", [])
    reader = next((t for t in graph.tasks if t.rsplit(":", 1)[-1] in READ_BY_OTHERS), None)
    if reader:
        return dict(all=True, why=[(reader, "axiom reads the classes of every module and chooses the tests itself")], modules=[], run=set(range(len(graph.tasks))))
    why, seeds, anything = [], {}, False
    parents = {m: [q for e, q, _ in graph.dirs if q != m and (e == "." or d.startswith(e + "/"))] for d, m, _ in graph.dirs}
    holders = {q for ps in parents.values() for q in ps}
    for f in files:
        if _match(f, always):
            why.append((f, "listed under \"everything\" in tandoor.json")); continue
        if _match(f, ignore):
            continue
        anything = True
        if any(f == d or f.startswith(d + "/") for d in graph.logic if d != ".") or f.startswith("buildSrc/"):
            why.append((f, "build logic")); continue
        if f.endswith(".versions.toml") and fork:
            libs, reason = catalog_change(root, f, fork, graph, at)
            if reason:
                why.append((f, reason))
            for m, names in graph.libs.items():
                if libs and libs & set(names):
                    seeds[m] = False
            continue
        if f.startswith(".github/") and os.environ.get("GITHUB_WORKFLOW_REF"):  # another workflow's file does not matter to this one
            if f.startswith(".github/workflows/") and f"/{f}@" not in os.environ["GITHUB_WORKFLOW_REF"]:
                texts = _texts(root, f, fork, at)  # one that others can call may be where this very job is written down
                if all(t is not None and "workflow_call" not in t for t in texts):
                    continue
        if any(d == f or d.startswith(f + "/") for d, _, _ in graph.dirs):
            why.append((f, "a folder of modules that changed as one, such as a submodule")); continue
        mod, d = graph.owner(f)
        if mod is None:
            if not _match(f, HARMLESS):
                why.append((f, "not inside any module; if no build reads it, list it under \"ignore\" in tandoor.json"))
            continue
        name = f.rsplit("/", 1)[-1]
        if name.startswith("settings.gradle") or name.endswith(".versions.toml"):
            why.append((f, "settings or versions")); continue
        inner = f[len(d) + 1:] if d != "." else f; holds = mod in holders
        if name.endswith((".gradle", ".gradle.kts")):
            if f not in graph.scripts:
                why.append((f, "a build script that is new here or shared")); continue
            old, new = _texts(root, f, fork, at)
            if new is None:
                why.append((f, "a build script was removed")); continue
            if REACHES_OUT.search(new) or REACHES_OUT.search(old or ""):
                why.append((f, "a build script that configures other modules")); continue
        if holds and _match(f, HARMLESS):
            continue
        if holds and not inner.startswith("src/"):
            why.append((f, "a folder that holds other modules")); continue
        test_only = bool(re.match(r"src/(test|androidTest|androidUnitTest|androidHostTest|androidDeviceTest|commonTest|jvmTest|desktopTest|iosTest|screenshotTest)(?![a-z])", inner)) and "ixtures" not in inner.split("/")[1]
        seeds[mod] = seeds.get(mod, True) and test_only
    # Tasks of a root project, or of a module with others inside its folder, often look through those folders (formatters, linters, reports).
    # Gradle is not told, so a change below them counts as a change to them.
    for m in list(seeds):
        for q in parents.get(m, []):
            seeds.setdefault(q, False)
    n = len(graph.tasks); tops = {m for d, m, top in graph.dirs if d == top}
    if anything:
        for m in tops | set(conf.get("always", [])) | {m for m, names in graph.libs.items() if READS_ALL & set(names)}:
            seeds.setdefault(m, False)
    if why:
        return dict(all=True, why=why, modules=sorted(seeds), run=set(range(n)))
    users = [[] for _ in range(n)]
    for i, ds in enumerate(graph.deps):
        for d in ds:
            users[d].append(i)
    # Everything that waits, directly or not, for a task of a changed module. One exception: where only tests changed, a module's other tasks give the same
    # result, so they matter inside that module only. That holds for tasks chosen for this reason, not for one that a real change elsewhere reaches ("strong").
    test_task = lambda i: "test" in graph.tasks[i].rsplit(":", 1)[-1].lower().replace("testfixture", "")
    hit, todo = {}, [(i, not seeds[m] or test_task(i)) for i, m in enumerate(graph.module) if m in seeds and not (m in tops and graph.tasks[i].rsplit(":", 1)[-1] in IDLE_ROOT_TASKS)]
    while todo:
        i, strong = todo.pop()
        if i in hit and (hit[i] or not strong):
            continue
        hit[i] = strong
        for u in users[i]:
            if strong:
                todo.append((u, True))
            elif graph.module[u] == graph.module[i]:
                todo.append((u, test_task(u)))
    run, todo = set(), list(hit)
    while todo:  # and everything those need, with what must follow it
        i = todo.pop()
        if i not in run:
            run.add(i); todo += graph.deps[i] + graph.after[i]
    if not any(graph.acts[i] for i in hit):
        run = set()
    todo = [i for i, t in enumerate(graph.tasks) if keep and (_match(t, keep) or _match(t.rsplit(":", 1)[-1], keep))]
    while todo:  # what tandoor.json says a later step always needs
        i = todo.pop()
        if i not in run:
            run.add(i); todo += graph.deps[i] + graph.after[i]
    return dict(all=False, why=[], modules=sorted(seeds), affected=sorted({graph.module[i] for i in hit if graph.acts[i]}), run=run)

