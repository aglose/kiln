"""What stands between this build and a quick start. Reads files only; starts no Gradle and changes nothing."""
import os, re
from pathlib import Path
from .core import REACHES_OUT, git
from .run import gradle_version

SKIP = {"build", ".gradle", ".git", "node_modules", ".idea", ".kotlin"}


def gradle_text(root):
    p = Path(root) / "gradle/wrapper/gradle-wrapper.properties"; m = re.search(r"gradle-(\d[^/]*)-(?:bin|all)\.zip", p.read_text(errors="replace")) if p.exists() else None
    return m[1] if m else "0.0"


def _files(root):
    listed = git(root, "ls-files", "-z", ok=True)
    if listed:  # the CI files may be above the Gradle project, at the top of the repository
        above = git(root, "ls-files", "-z", "--", *(":(top)" + p for p in (".github", ".gitlab-ci*", ".circleci", ".buildkite", ".teamcity", "bitrise.yml", "azure-pipelines*", "Jenkinsfile*", "codemagic.yaml", "cloudbuild*", "greenlight.toml")), ok=True) or ""
        return list(dict.fromkeys(f for f in (listed + "\0" + above).split("\0") if f))
    return [os.path.relpath(os.path.join(d, f), root) for d, ds, fs in os.walk(root) if not ds.__setitem__(slice(None), [x for x in ds if x not in SKIP]) for f in fs]


def _props(p):
    out = {}
    if p.exists():
        for ln in p.read_text(errors="replace").splitlines():
            if "=" in ln and not ln.lstrip().startswith(("#", "!")):
                k, v = ln.split("=", 1); out[k.strip()] = v.strip()
    return out


def gradle_commands(root, files):
    """Every Gradle command line in the CI files -> [(file, line number, command)]"""
    ci = [f for f in files if re.search(r"(^|/)(\.github/(workflows|actions)/.*\.ya?ml|\.gitlab-ci.*\.yml|\.circleci/.*\.ya?ml|\.buildkite/.*|bitrise\.yml|azure-pipelines.*\.yml|Jenkinsfile.*|\.teamcity/.*|codemagic\.yaml|cloudbuild.*\.ya?ml)$", f)]
    out = []
    for f in ci:
        try:
            lines = (Path(root) / f).read_text(errors="replace").splitlines()
        except OSError:
            continue
        i = 0
        while i < len(lines):
            n, ln = i + 1, lines[i]
            while ln.rstrip().endswith("\\") and i + 1 < len(lines):
                i += 1; ln = ln.rstrip()[:-1] + " " + lines[i].strip()
            m = re.search(r"(?:^|[\s\"'(;&|])(?:\./gradlew|gradlew|gradle|tandoorw)\s+(-{1,2}\w[^#\n]*|:?[A-Za-z][^#\n]*|\$\{\{[^#\n]*)", ln)
            if m and not re.match(r"\s*(#|-?\s*(name|uses|description)\s*:|//|key\s*:|path\s*:)", ln):
                cmd = re.split(r"\s(?:\|\||&&|\||;|>|2>)", m[1])[0].strip().strip("\"'`)")
                if not re.match(r"(wrapper|and|or|is|the|to|in|build caches?)\b(?!\s*--)", cmd):
                    out.append((f, n, cmd))
            i += 1
    return out


def runs_on(root, f):
    """When a GitHub workflow starts, read roughly from its text: 'pull requests', 'pushes', both, or something else."""
    if "/workflows/" not in f:
        return ""
    head = re.split(r"(?m)^jobs\s*:", (Path(root) / f).read_text(errors="replace"))[0]
    return " and ".join(n for w, n in (("pull_request", "pull requests"), ("push", "pushes"), ("workflow_call", "called by another workflow")) if re.search(r"(?m)^\s*(-\s*|on\s*:.*)?\b" + w + r"\b", head)) or "other"


def examine(root):
    root = Path(root); files = _files(root); fs = set(files); ver = gradle_version(root); cmds = gradle_commands(root, files); props = _props(root / "gradle.properties"); f = []
    def add(level, title, detail, fix=None, where=()):
        f.append(dict(level=level, title=title, detail=detail, fix=fix, where=list(where)[:8], count=len(where)))
    def grep(pattern, names):
        rx = re.compile(pattern); hits = []
        for n in names:
            try:
                for i, ln in enumerate((root / n).read_text(errors="replace").splitlines(), 1):
                    if rx.search(ln) and not re.search(r"(?i)\b(providers|\w*exec\w*(Operations|Ops)?)\.exec\s*[{(]", ln) and not ln.lstrip().startswith(("//", "*", "#")):
                        hits.append(f"{n}:{i}")
            except OSError:
                pass
        return list(dict.fromkeys(hits))
    scripts = [n for n in files if n.endswith((".gradle", ".gradle.kts"))]
    logic_dirs = set()
    for s in ("settings.gradle", "settings.gradle.kts"):
        if s in fs:
            logic_dirs.update(re.findall(r"includeBuild\s*\(?\s*[\"']([^\"']+)", (root / s).read_text(errors="replace")))
    if any(n.startswith("buildSrc/") for n in files):
        logic_dirs.add("buildSrc")
    logic = scripts + [n for n in files if n.endswith((".kt", ".java", ".groovy", ".kts")) and any(n.startswith(d.lstrip("./") + "/") for d in logic_dirs)]
    v = gradle_text(root)
    if ver == (0, 0):
        add("stop", "Gradle version unknown", "gradle/wrapper/gradle-wrapper.properties has no version Tandoor recognises.", "Check the wrapper's distributionUrl.")
    elif ver < (8, 5):
        add("stop", f"Gradle {v}", "Tandoor needs 8.5 or later.", "Upgrade Gradle first. Until then only `tandoor affected` ideas apply.")
    elif ver < (8, 6):
        add("work", f"Gradle {v}", "The saved setup cannot be moved between machines before 8.6.", "Upgrade to 8.6 or later; 9.1 or later is best.")
    elif ver < (9, 1):
        add("note", f"Gradle {v}", "Works. From 9.1 a pull request can also skip writing a setup it will throw away, and unused -P values no longer discard the setup.", "Upgrade to 9.1 or later when convenient.")
    else:
        add("ok", f"Gradle {v}", "Everything Tandoor uses is available.")
    ci_props = [n for n in files if n.endswith("gradle.properties") and re.search(r"(^|/)(\.github|\.circleci|\.buildkite|ci)/", n)]
    def on_in_ci(key, flag):
        return [n for n in ci_props if _props(root / n).get(key) == "true"] + [f"{a}:{n}" for a, n, c in cmds if re.search(rf"(^|\s)({flag})(\s|$)", c)]
    cc = props.get("org.gradle.configuration-cache", props.get("org.gradle.unsafe.configuration-cache"))
    if cc == "true":
        prob = props.get("org.gradle.configuration-cache.problems", props.get("org.gradle.unsafe.configuration-cache-problems"))
        add("work" if prob == "warn" else "ok", "Configuration cache on" + (", but its problems are only warnings" if prob == "warn" else ""), "Tandoor carries this cache between machines." + (" With warnings, a reused setup can silently be wrong." if prob == "warn" else ""), "Fix the reported problems, then remove the `problems=warn` line." if prob == "warn" else None)
    elif on_in_ci("org.gradle.configuration-cache", "--configuration-cache"):
        add("note", "Configuration cache on in CI only", "Tandoor carries it for the commands that have it.", None, on_in_ci("org.gradle.configuration-cache", "--configuration-cache"))
    else:
        add("work", "Configuration cache off", "This is the main thing to port. Without it Gradle repeats its whole setup on every machine.", "Follow the tandoor-config-cache recipe: one CI job at a time, starting with `--configuration-cache` on the command line.")
    bad = [(r"\.buildFinished\b|\bbuildFinished\s*\{|addBuildListener|addListener\s*\(", "Build listeners", "not allowed with the configuration cache", "Use a build service or a Flow action."),
           (r"\bexec\s*\{|\.execute\(\)|ProcessBuilder\(|Runtime\.getRuntime\(\)\.exec", "Commands started from build scripts", "fails or discards the setup when run during configuration; fine inside a task", "Use providers.exec { } or a value source, read by the task that needs it."),
           (r"System\.(currentTimeMillis|nanoTime)\(|\b(new Date\(\)|Date\(\)|Instant\.now|LocalDate(Time)?\.now)", "The time of day in build scripts", "a value that differs on every run discards the setup every time", "Move it into a task, or give CI a fixed value for pull requests."),
           (r"(GITHUB_(RUN|SHA|REF)|CI_JOB|CI_PIPELINE|BUILD_NUMBER|BUILDKITE_BUILD|CIRCLE_BUILD|BITRISE_BUILD)", "CI run numbers read by the build", "every run has another value, so the setup is discarded each time if this is read during configuration", "Read it inside a task, or pass it only to release jobs."),
           (r"\b(taskGraph\.(whenReady|hasTask)|gradle\.startParameter|gradle\.taskGraph)", "The build looks at what was asked for", "usually fine, sometimes blocks the configuration cache", "Check with the configuration cache report.")]
    for rx, title, detail, fix in bad:
        hits = grep(rx, list(dict.fromkeys(logic)))
        if hits:
            add("work" if "CI run" in title or "time of day" in title else "check", title, detail[0].upper() + detail[1:] + ".", fix, hits)
    out = [n for n in scripts if REACHES_OUT.search((root / n).read_text(errors="replace")) if (root / n).exists()]
    if out:
        add("note", "Scripts that configure other modules", "An edit to one of these counts as a change to everything.", "Move shared setup into convention plugins, when convenient.", out)
    text = "\n".join((root / n).read_text(errors="replace") for n in scripts[:400] + ["gradle/libs.versions.toml"] if (root / n).exists())
    if re.search(r"com\.gradle\.(develocity|enterprise)", text):
        add("check", "Develocity in use", "Its paid Setup Cache does part of the same job. Tandoor's gain may be smaller.", "Measure with Develocity as it is today, then with Tandoor added.")
    if re.search(r"dependency-?analysis", text, re.I):
        add("check", "Dependency analysis plugin", "buildHealth compiles and inspects every module.", "On pull requests run it through `tandoor run --base`, and in full every night.")
    if props.get("org.gradle.parallel") != "true" and not on_in_ci("org.gradle.parallel", "--parallel"):
        add("work", "Modules are built one at a time", "org.gradle.parallel is not on.", "Set org.gradle.parallel=true.")
    if props.get("org.gradle.caching") != "true" and not on_in_ci("org.gradle.caching", "--build-cache"):
        add("work", "Build cache off", "org.gradle.caching is not on, so every CI machine rebuilds unchanged modules.", "Set org.gradle.caching=true and let CI keep the cache.")
    if props.get("org.gradle.vfs.watch") == "false":
        add("note", "File watching off", "Slower on developers' machines.", "Remove org.gradle.vfs.watch=false.")
    for rx, title, detail, fix in [(r"--no-configuration-cache", "CI commands that turn the configuration cache off", "Tandoor cannot save the setup for these.", "Fix the plugin behind it, or leave this job as it is."),
                                   (r"(^|\s)clean(\s|$)", "CI commands that clean first", "A fresh machine is already clean.", "Remove `clean`."),
                                   (r"--no-build-cache|--rerun-tasks", "CI commands that ignore the build cache", "Everything is rebuilt.", "Keep this for release builds only."),
                                   (r"-P\S+=.*(\$\{\{\s*github\.(run|sha)|\$\w*(NUMBER|SHA|RUN|COMMIT|DATE))", "CI commands with a value that changes every run", "Before Gradle 9.1 any such -P value discards the setup.", "Pass it only to release jobs, or move to Gradle 9.1 or later.")]:
        hits = [f"{a}:{n}" for a, n, c in cmds if re.search(rx, c)] if "changes every run" not in title or ver < (9, 1) else []
        if hits:
            add("work" if "changes every run" in title or "clean" in title else "check", title, detail, fix, hits)
    reads = {}
    for n in dict.fromkeys(logic):
        try:
            for m in re.finditer(r"""(?:environmentVariable\(|getenv\(|System\.env\.|getenv\(\)\[|System\.env\[)\s*["']?([A-Za-z_][A-Za-z0-9_]*)""", (root / n).read_text(errors="replace")):
                reads.setdefault(m[1], n)
        except OSError:
            pass
    flows = [n for n in files if re.search(r"(^|/)\.github/(workflows|actions)/.*\.ya?ml$", n)]; given = {}
    for n in flows:
        for i, ln in enumerate((root / n).read_text(errors="replace").splitlines(), 1):
            m = re.match(r"\s*-?\s*([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.+)$", ln)
            if m and m[1] != "GRADLE_ENCRYPTION_KEY" and (m[1] in reads or m[1].startswith("ORG_GRADLE_PROJECT_")):
                given.setdefault(m[1], []).append((m[2].strip(), f"{m[1]} ({n}:{i})"))
    side = re.compile(r"github\.(ref|event_name|event\b|base_ref|head_ref)"); hidden = {k: v for k, v in given.items() if any("secrets." in x for x, _ in v)}
    differ = [k for k, v in hidden.items() if len({x for x, _ in v}) > 1 or any(side.search(x) for x, _ in v)]
    if differ:
        add("work", "Secrets the build reads while it sets up, with more than one value in CI", "A setup saved with one value is not reused with another, and pull requests could read that secret out of it.", "Save only from a run with the pull request's values: `tandoor prepare`, see the tandoor-tools recipe.", [w for k in differ for _, w in given[k]])
    same = [w for k, v in hidden.items() if k not in differ for _, w in v] + [f"{a}:{n}" for a, n, c in cmds if re.search(r"-P\S+=\S*\$\{\{\s*secrets\.", c)]
    if same:
        add("check", "Secrets the build may read while it sets up", "They end up in the saved setup, which every pull request with the key can open.", "Save only from a run that sees the same values as pull requests.", same)
    vary = [w for k, v in given.items() if k not in hidden for x, w in v if side.search(x)]
    if vary:
        add("work", "Settings that differ between the main branch and pull requests, read while the build sets up", "Gradle sets up again when such a value is not the one it was saved with.", "Save with the pull request's values: `tandoor prepare`, see the tandoor-tools recipe.", vary)
    warm = [f"{n}:{i}" for n in flows for txt in [(root / n).read_text(errors="replace")] if re.search(r"(?m)^[^#\n]*(\bwarm|TANDOOR_WARM)\s*:\s*['\"]?true", txt) for i, ln in enumerate(txt.splitlines(), 1) if re.match(r"\s*-?\s*(?!GRADLE_ENCRYPTION_KEY|encryption-key)[A-Za-z_][\w-]*\s*:.*secrets\.", ln)]
    if warm:
        add("check", "Secrets next to a warm Gradle", "With `warm`, every variable of the job that saves ends up in the saved file, whether or not the build reads it.", "Give the saving job only what pull requests may see, or save with `tandoor prepare`.", warm)
    clean = [n for n in flows if "gradle/actions/setup-gradle" in (root / n).read_text(errors="replace") and not re.search(r"cache-cleanup\s*:\s*['\"]?never", (root / n).read_text(errors="replace"))]
    if clean:
        add("note", "setup-gradle cleans its cache", "The cleanup removes downloads that the saved setup points to.", "In jobs that use Tandoor: `cache-cleanup: never`.", clean)
    ci = "\n".join((root / n).read_text(errors="replace") for n in files if re.search(r"(^|/)\.github/", n) and n.endswith((".yml", ".yaml")))
    tools = [t for t, there in (("greenlight", any(n.rsplit("/", 1)[-1] == "greenlight.toml" for n in files) or "aglose/greenlight" in ci), ("axiom", "aglose/axiom" in ci), ("apksim", "apksim" in ci)) if there]
    if tools:
        add("note", "Used here: " + ", ".join(tools), "They read what Gradle makes, so Tandoor only carries the setup over and skips nothing in their jobs.", "Follow the tandoor-tools recipe.")
    old = set()
    for step in re.split(r"(?m)^(?=\s*- )", ci):
        m = re.search(r"aglose/axiom@(\S+)", step)
        if m and re.search(r"mode\s*:\s*['\"]?pr\b", step):
            v2 = re.search(r"version\s*:\s*['\"]?v?(\d+)\.(\d+)", step) or re.match(r"v?(\d+)\.(\d+)", m[1])
            if not v2 or (0, 6) <= (int(v2[1]), int(v2[2])) <= (0, 11):
                old.add(f"{v2[1]}.{v2[2]}" if v2 else m[1])
    if old:
        add("check", f"axiom {', '.join(sorted(old))}", "axiom 0.6 to 0.11, in mode pr, makes the setup depend on every environment variable, so each CI run starts over.", "Hide the variables that differ per run; see the tandoor-tools recipe.")
    mods = len([n for n in scripts if n.rsplit("/", 1)[-1].startswith("build.gradle") or re.search(r"[^/]+\.gradle(\.kts)?$", n)])
    return dict(gradle=v, build_scripts=mods, build_logic=sorted(logic_dirs), isolated_projects=props.get("org.gradle.unsafe.isolated-projects", props.get("org.gradle.isolated-projects")) == "true", findings=f, ci_commands=[dict(file=a, line=n, command=c, runs_on=runs_on(root, a)) for a, n, c in cmds])


MARK = {"stop": "STOP ", "work": "FIX  ", "check": "CHECK", "note": "NOTE ", "ok": "OK   "}


def text(r):
    o = [f"Gradle {r['gradle']}, {r['build_scripts']} build scripts, build logic in {', '.join(r['build_logic']) or 'no separate build'}, {len(r['ci_commands'])} Gradle commands in CI files", ""]
    for lv in ("stop", "work", "check", "note", "ok"):
        for x in r["findings"]:
            if x["level"] == lv:
                o.append(f"{MARK[lv]} {x['title']}" + (f" ({x['count']} place{'s' if x['count'] > 1 else ''})" if x["count"] else "")); o.append(f"      {x['detail']}")
                if x["where"]:
                    o.append("      " + ", ".join(x["where"][:4]) + (" ..." if x["count"] > 4 else ""))
                if x["fix"]:
                    o.append(f"      -> {x['fix']}")
    if r["ci_commands"]:
        o += ["", "Gradle commands found in CI, and what starts them:"] + [f"  {c['command'][:110]}    ({c['file'].rsplit('/', 1)[-1]}:{c['line']}{'; ' + c['runs_on'] if c['runs_on'] else ''})" for c in r["ci_commands"][:25]]
    return "\n".join(o)
