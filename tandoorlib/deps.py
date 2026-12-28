"""Questions about dependencies, answered from a snapshot of what Gradle knows. Gradle runs only when a build file has changed since."""
import collections, hashlib, json, os, re, subprocess, tempfile
from pathlib import Path
from .core import HOME, TandoorError, SETUP, git


def _key(root):
    """The content of every build file and all build logic."""
    listed = git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard", ok=True)
    names = [f for f in (listed or "").split("\0") if f]
    logic = {m for s in ("settings.gradle", "settings.gradle.kts") if (Path(root) / s).exists() for m in re.findall(r"includeBuild\s*\(?\s*[\"']([^\"']+)", (Path(root) / s).read_text(errors="replace"))}
    h = hashlib.sha256((HOME / "gradle/graph.init.gradle").read_bytes())
    for n in sorted(set(names)):
        if SETUP.search(n) or any(n.startswith(d.rstrip("/") + "/") for d in logic):
            try:
                h.update(n.encode() + b"\0" + (Path(root) / n).read_bytes() + b"\0")
            except OSError:
                pass
    return h.hexdigest()


def snapshot(root, extra=(), fresh=False):
    root = Path(root); f = root / ".gradle/tandoor/modules.json"; key = _key(root)
    if f.exists() and not fresh:
        d = json.loads(f.read_text())
        if d["key"] == key:
            return d["modules"], False
    with tempfile.TemporaryDirectory(prefix="tandoor-") as t:
        r = subprocess.run((["./gradlew"] if os.access(root / "gradlew", os.X_OK) else ["bash", "./gradlew"]) + ["-q", "-I", str(HOME / "gradle/graph.init.gradle"), "-Dtandoor.out=" + t, "--no-configuration-cache", "-Dorg.gradle.unsafe.isolated-projects=false", "-Dorg.gradle.isolated-projects=false", "-Dorg.gradle.configureondemand=false", ":help", *extra], cwd=root, capture_output=True, text=True)
        parts = [json.loads(p.read_text()) for p in sorted(Path(t).glob("build-*.json"))]
    if r.returncode or not parts:
        raise TandoorError("Gradle could not describe the build:\n" + "\n".join((r.stderr or r.stdout).strip().splitlines()[:25]))
    mods = {}
    for b in parts:
        pre = "" if b["build"] == ":" else b["build"]
        for p, m in b["modules"].items():
            for k in ("deps", "code"):
                m[k] = [pre + d if d != ":" else pre + ":" for d in m[k]]
            m.pop("tasks", None); m["build"] = b["build"]
            mods[pre + p if p != ":" else pre + ":"] = m
    f.parent.mkdir(parents=True, exist_ok=True); f.write_text(json.dumps(dict(key=key, modules=mods)))
    return mods, True


def reach(mods, start, back=False):
    nxt = collections.defaultdict(set)
    for m, v in mods.items():
        for d in v["deps"]:
            (nxt[d] if back else nxt[m]).add(m if back else d)
    seen, todo = set(), [start]
    while todo:
        for x in nxt[todo.pop()] - seen:
            seen.add(x); todo.append(x)
    return seen


def why(mods, a, b):
    """Shortest way from module a to module or library b."""
    prev, todo = {a: None}, collections.deque([a])
    while todo:
        m = todo.popleft()
        if m == b or b in mods.get(m, {}).get("ext", []):
            way = [b] if m != b else []
            while m is not None:
                way.append(m); m = prev[m]
            return way[::-1]
        for d in mods.get(m, {}).get("deps", []):
            if d not in prev:
                prev[d] = m; todo.append(d)
    return None


PKG = re.compile(r"^\s*package\s+([\w.`]+)", re.M)
CODE = (".kt", ".java")


def unused(mods, only=None):
    """Module dependencies whose code is never mentioned. A quick hint read from the sources, not proof: nothing is compiled."""
    text, names, pkgs = {}, {}, {}
    def load(m):
        if m in text:
            return
        t, n, ps = [], set(), set(); src = Path(mods[m]["dir"]) / "src"
        for d, ds, fs in os.walk(src):
            for f in fs:
                if f.endswith(CODE) or (f.endswith(".xml") and "/res" in d or f == "AndroidManifest.xml"):
                    s = Path(d, f).read_text(errors="replace"); t.append(s)
                    if f.endswith(CODE) and not re.search(r"/src/\w*[tT]est(?!Fixtures)", d):
                        p = PKG.search(s)
                        if p:
                            ps.add(p[1].replace("`", "")); n.update(re.findall(r"^\s*(?:(?:public|internal|abstract|open|sealed|data|value|inline|enum|annotation|expect|actual|final|fun)\s+)*(?:class|interface|object|typealias)\s+(\w+)", s, re.M))
                            n.update(re.findall(r"^(?:(?:public|inline|suspend|operator|infix|tailrec|expect|actual|const|@\w+(?:\([^)]*\))?)\s+)*(?:fun|val|var)\s+(?:<[^>]*>\s*)?(?:[\w<>?,* ]+\.)?(\w+)", s, re.M))
        text[m], names[m], pkgs[m] = "\n".join(t), n, ps
    out = []
    for m in ([only] if only else sorted(mods)):
        if m not in mods:
            raise TandoorError(f"no module {m}")
        load(m); words = None
        if not text[m].strip():
            continue  # a module without code of its own only groups others
        for d in mods[m]["code"]:
            if d not in mods:
                continue
            load(d)
            if not names[d]:
                continue
            words = words if words is not None else set(re.findall(r"\w+", text[m]))
            if not (names[d] & words) and not any(p in text[m] for p in pkgs[d]):
                hidden = "Contributes" in text[d] or "@Module" in text[d] or "@AutoService" in text[d]
                out.append((m, d, "it adds bindings or services, so it may be needed anyway" if hidden else ""))
    return out
