"""What stands between this build and a quick start. Reads files only; starts no Gradle and changes nothing."""
import os, re
from pathlib import Path
from .core import REACHES_OUT, git
from .run import gradle_version

SKIP = {"build", ".gradle", ".git", "node_modules", ".idea", ".kotlin"}


def _files(root):
    listed = git(root, "ls-files", "-z", ok=True)
    if listed:
        return [f for f in listed.split("\0") if f]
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
            m = re.search(r"(?:^|[\s\"'(;&|])(?:\./gradlew|gradlew|gradle)\s+(-{1,2}\w[^#\n]*|:?[A-Za-z][^#\n]*)", ln)
            if m and not re.match(r"\s*(#|-?\s*(name|uses|description)\s*:|//|key\s*:|path\s*:)", ln):
                cmd = re.split(r"\s(?:\|\||&&|\||;|>|2>)", m[1])[0].strip().strip("\"'`)")
                if not re.match(r"(wrapper|and|or|is|the|to|in|build caches?)\b(?!\s*--)", cmd):
                    out.append((f, n, cmd))
            i += 1
    return out


def examine(root):
    root = Path(root); files = _files(root); fs = set(files); ver = gradle_version(root); props = _props(root / "gradle.properties"); f = []
    def add(level, title, detail, fix=None, where=()):
        f.append(dict(level=level, title=title, detail=detail, fix=fix, where=list(where)[:8], count=len(where)))
    def grep(pattern, names):
        rx = re.compile(pattern); hits = []
        for n in names:
            try:
                for i, ln in enumerate((root / n).read_text(errors="replace").splitlines(), 1):
                    if rx.search(ln) and not ln.lstrip().startswith(("//", "*", "#")):
                        hits.append(f"{n}:{i}")
            except OSError:
                pass
        return hits
    scripts = [n for n in files if n.endswith((".gradle", ".gradle.kts"))]
    logic_dirs = set()
    for s in ("settings.gradle", "settings.gradle.kts"):
        if s in fs:
            logic_dirs.update(re.findall(r"includeBuild\s*\(?\s*[\"']([^\"']+)", (root / s).read_text(errors="replace")))
    if any(n.startswith("buildSrc/") for n in files):
        logic_dirs.add("buildSrc")
    logic = scripts + [n for n in files if n.endswith((".kt", ".java", ".groovy", ".kts")) and any(n.startswith(d.lstrip("./") + "/") for d in logic_dirs)]
    v = ".".join(map(str, ver))
    if ver == (0, 0):
        add("stop", "Gradle version unknown", "gradle/wrapper/gradle-wrapper.properties has no version Kiln recognises.", "Check the wrapper's distributionUrl.")
    elif ver < (8, 5):
        add("stop", f"Gradle {v}", "Kiln needs 8.5 or later.", "Upgrade Gradle first. Until then only `kiln affected` ideas apply.")
    elif ver < (8, 6):
        add("work", f"Gradle {v}", "The saved setup cannot be moved between machines before 8.6.", "Upgrade to 8.6 or later; 9.1 or later is best.")
    elif ver < (9, 1):
        add("note", f"Gradle {v}", "Works. From 9.1 a pull request can also skip writing a setup it will throw away, and unused -P values no longer discard the setup.", "Upgrade to 9.1 or later when convenient.")
    else:
        add("ok", f"Gradle {v}", "Everything Kiln uses is available.")
    cc = props.get("org.gradle.configuration-cache", props.get("org.gradle.unsafe.configuration-cache"))
    if cc == "true":
        prob = props.get("org.gradle.configuration-cache.problems", props.get("org.gradle.unsafe.configuration-cache-problems"))
        add("work" if prob == "warn" else "ok", "Configuration cache on" + (", but its problems are only warnings" if prob == "warn" else ""), "Kiln carries this cache between machines." + (" With warnings, a reused setup can silently be wrong." if prob == "warn" else ""), "Fix the reported problems, then remove the `problems=warn` line." if prob == "warn" else None)
    else:
        add("work", "Configuration cache off", "This is the main thing to port. Without it Gradle repeats its whole setup on every machine.", "Follow the kiln-config-cache recipe: one CI job at a time, starting with `--configuration-cache` on the command line.")
    bad = [(r"\.buildFinished\b|\bbuildFinished\s*\{|addBuildListener|addListener\s*\(", "Build listeners", "not allowed with the configuration cache", "Use a build service or a Flow action."),
           (r"\bexec\s*\{|\.execute\(\)|ProcessBuilder\(|Runtime\.getRuntime\(\)\.exec", "Commands started from build scripts", "fails or discards the setup when run during configuration; fine inside a task", "Use providers.exec { } or a value source, read by the task that needs it."),
           (r"System\.(currentTimeMillis|nanoTime)\(|\b(new Date\(\)|Date\(\)|Instant\.now|LocalDate(Time)?\.now)", "The time of day in build scripts", "a value that differs on every run discards the setup every time", "Move it into a task, or give CI a fixed value for pull requests."),
           (r"(GITHUB_(RUN|SHA|REF)|CI_JOB|CI_PIPELINE|BUILD_NUMBER|BUILDKITE_BUILD|CIRCLE_BUILD|BITRISE_BUILD)", "CI run numbers read by the build", "every run has another value, so the setup is discarded each time if this is read during configuration", "Read it inside a task, or pass it only to release jobs."),
           (r"\b(taskGraph\.(whenReady|hasTask)|gradle\.startParameter|gradle\.taskGraph)", "The build looks at what was asked for", "usually fine, sometimes blocks the configuration cache", "Check with the configuration cache report.")]
    for rx, title, detail, fix in bad:
        hits = grep(rx, logic)
        if hits:
            add("work" if "CI run" in title or "time of day" in title else "check", title, detail[0].upper() + detail[1:] + ".", fix, hits)
    out = [n for n in scripts if REACHES_OUT.search((root / n).read_text(errors="replace")) if (root / n).exists()]
    if out:
        add("note", "Scripts that configure other modules", "An edit to one of these counts as a change to everything.", "Move shared setup into convention plugins, when convenient.", out)
    text = "\n".join((root / n).read_text(errors="replace") for n in scripts[:400] + ["gradle/libs.versions.toml"] if (root / n).exists())
    if re.search(r"com\.gradle\.(develocity|enterprise)", text):
        add("check", "Develocity in use", "Its paid Setup Cache does part of the same job. Kiln's gain may be smaller.", "Measure with Develocity as it is today, then with Kiln added.")
    if re.search(r"dependency-?analysis", text, re.I):
        add("check", "Dependency analysis plugin", "buildHealth compiles and inspects every module.", "On pull requests run it through `kiln run --base`, and in full every night.")
    if props.get("org.gradle.parallel") != "true":
        add("work", "Modules are built one at a time", "org.gradle.parallel is not on.", "Set org.gradle.parallel=true.")
    if props.get("org.gradle.caching") != "true":
        add("work", "Build cache off", "org.gradle.caching is not on, so every CI machine rebuilds unchanged modules.", "Set org.gradle.caching=true and let CI keep the cache.")
    if props.get("org.gradle.vfs.watch") == "false":
        add("note", "File watching off", "Slower on developers' machines.", "Remove org.gradle.vfs.watch=false.")
    cmds = gradle_commands(root, files)
    for rx, title, detail, fix in [(r"--no-configuration-cache", "CI commands that turn the configuration cache off", "Kiln cannot save the setup for these.", "Fix the plugin behind it, or leave this job as it is."),
                                   (r"(^|\s)clean(\s|$)", "CI commands that clean first", "A fresh machine is already clean.", "Remove `clean`."),
                                   (r"--no-build-cache|--rerun-tasks", "CI commands that ignore the build cache", "Everything is rebuilt.", "Keep this for release builds only."),
                                   (r"-P\S+=.*(\$\{\{\s*github\.(run|sha)|\$\w*(NUMBER|SHA|RUN|COMMIT|DATE))", "CI commands with a value that changes every run", "Before Gradle 9.1 any such -P value discards the setup.", "Pass it only to release jobs, or move to Gradle 9.1 or later.")]:
        hits = [f"{a}:{n}" for a, n, c in cmds if re.search(rx, c)]
        if hits:
            add("work" if "changes every run" in title or "clean" in title else "check", title, detail, fix, hits)
    mods = len([n for n in scripts if n.rsplit("/", 1)[-1].startswith("build.gradle") or re.search(r"[^/]+\.gradle(\.kts)?$", n)])
    return dict(gradle=v, build_scripts=mods, build_logic=sorted(logic_dirs), isolated_projects=props.get("org.gradle.unsafe.isolated-projects", props.get("org.gradle.isolated-projects")) == "true", findings=f, ci_commands=[dict(file=a, line=n, command=c) for a, n, c in cmds])


MARK = {"stop": "STOP ", "work": "FIX  ", "check": "CHECK", "note": "NOTE ", "ok": "OK   "}


def text(r):
    o = [f"Gradle {r['gradle']}, {r['build_scripts']} build scripts, build logic in {', '.join(r['build_logic']) or 'no separate build'}, {len(r['ci_commands'])} Gradle commands in CI files", ""]
    for lv in ("stop", "work", "check", "note", "ok"):
        for x in r["findings"]:
            if x["level"] == lv:
                o.append(f"{MARK[lv]} {x['title']}" + (f" ({x['count']} places)" if x["count"] else "")); o.append(f"      {x['detail']}")
                if x["where"]:
                    o.append("      " + ", ".join(x["where"][:4]) + (" ..." if x["count"] > 4 else ""))
                if x["fix"]:
                    o.append(f"      -> {x['fix']}")
    if r["ci_commands"]:
        o += ["", "Gradle commands found in CI:"] + [f"  {c['command'][:110]}    ({c['file'].rsplit('/', 1)[-1]}:{c['line']})" for c in r["ci_commands"][:25]]
    return "\n".join(o)
