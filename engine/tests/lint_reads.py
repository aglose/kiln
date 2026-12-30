"""Check that everything lint looks at is in the list that decides whether its result is used again.

    python3 -B tests/lint_reads.py [PROJECT [ARGUMENT OF tandoor lint…]]

Runs lint for one module at a time under strace and compares every path it asks for, also in vain, with `lint/inputs` of
that module. Without a project it takes the one of lint_keep.py. Linux only. Needs strace, tandoor in PATH, a JDK, the
Android SDK and version 24.0 of its command line tools. Prints no name of a file of the project, only its kind.
"""
import ast
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

SDK = Path(os.environ["ANDROID_HOME"]).resolve()
JAVA = Path(os.environ["JAVA_HOME"]).resolve()
HOME = Path.home()
# What lint looks for beside every file and in every folder above. The list names those that exist.
LOCAL = {"build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "gradle.properties", "local.properties",
         "gradle/wrapper/gradle-wrapper.properties", "proguard.cfg", "proguard-project.txt", "project.properties", "AndroidManifest.xml", "assets", "res",
         "libs", "gen", "bin/classes", "target/classes", "lint.jar", ".classpath", "gradle/libs.versions.toml", "src"}
BESIDE = {"lint.xml", "build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "gradle"}
CALL = re.compile(r'^(?:\d+ +)?(\w+)\((?:AT_FDCWD, )?"((?:[^"\\]|\\.)*)"(.*)$')
LINE = re.compile(r'^([a-z]+) ("(?:[^"\\]|\\.)*") ?(.*)$')


def shim(folder, traces):
    """A JDK that is the real one, except that strace watches the process that runs lint."""
    java = folder / "java"
    (java / "bin").mkdir(parents=True)
    for d, skip in ((JAVA, "bin"), (JAVA / "bin", "java")):
        for f in d.iterdir():
            if f.name != skip:
                (java / f.relative_to(JAVA)).symlink_to(f)
    program = java / "bin/java"
    program.write_text(f"""#!/bin/bash
for a in "$@"; do
  case "$a" in */LintJobs.java) exec strace -f -qq -s 4096 -e trace=%file -o "{traces}/$$" "{JAVA}/bin/java" "$@";; esac
done
exec "{JAVA}/bin/java" "$@"
""")
    program.chmod(0o755)
    return java


def asked(trace, cwd):
    """Every path with whether something was there, whether a folder was opened to list it, whether anything opened it, and
    one of the calls."""
    seen, begun = {}, {}
    with open(trace, encoding="utf-8", errors="surrogateescape") as lines:
        for line in lines:
            thread = line.split(" ", 1)[0]
            if " resumed>" in line and thread in begun:
                line = begun.pop(thread) + line.split(" resumed>", 1)[1]
            elif "<unfinished ...>" in line:
                begun[thread] = line.split("<unfinished ...>")[0]
                continue
            note(seen, line, cwd)
    for line in begun.values():
        note(seen, line, cwd)
    return seen


def note(seen, line, cwd):
    m = CALL.match(line)
    if not m:
        return
    call, text, rest = m.groups()
    path = ast.literal_eval(f'b"{text}"').decode("utf-8", "surrogateescape")
    path = os.path.normpath(os.path.join(cwd, path))
    there, listed, opened, _ = seen.get(path, (False, False, False, ""))
    seen[path] = (there or "ENOENT" not in rest and "ENOTDIR" not in rest, listed or "O_DIRECTORY" in rest, opened or call.startswith("open"), line.strip()[:300])


class Inputs:
    def __init__(self, root, module):
        self.root, self.out = root, root / ".tandoor"
        self.files, self.folders, self.modules, self.sources, self.local, self.above = (set() for _ in range(6))
        for line in (module / "inputs").read_text().splitlines():
            m = LINE.match(line)
            if not m or m[1] not in ("told", "module", "checks", "tool", "beside", "descriptor", "java", "sdk", "root", "gradle", "sources", "local", "heard"):
                continue
            path = ast.literal_eval(m[2])
            if not path.startswith("/"):
                continue
            path = os.path.normpath(path)
            if m[1] == "local":
                self.local.add(path)
                self.above.update((path, *map(str, Path(path).parents)))
                self.above.update(str(Path(path, name).parent) for name in LOCAL)
                continue
            if m[1] == "sources" and m[3].startswith("sources "):
                self.sources.add(path)
                self.above.update(map(str, Path(path).parents))
                continue
            self.files.add(path)
            self.above.update(map(str, Path(path).parents))
            if m[3].startswith("folder "):
                self.folders.add(path)
            elif m[1] == "module":
                self.modules.add(path)

    def names(self, path, listed, opened):
        if Path(path).name == "lint.xml" and Path(path).parent.is_dir() and path not in self.files:
            return str(Path(path).parent) in self.above | self.modules or any(str(a) in self.folders | self.modules for a in Path(path).parents)
        if path in self.files and not (listed and path not in self.folders | self.modules):
            return True
        p = Path(path)
        if any(str(a) in self.folders for a in p.parents):
            return True
        # What lint asks for in the folder that it takes for that of a module.
        for a in p.parents:
            if str(a) in self.local:
                below = p.relative_to(a)
                if any(str(b) in LOCAL - {"src"} for b in (below, *below.parents)) or str(below) == "src" and not listed:
                    return True
        # Below a folder with sources lint walks through everything and takes the sources.
        if any(str(a) in self.sources for a in (p, *p.parents)) and (p.suffix in (".java", ".kt", ".kts") or not opened or p.is_dir()):
            return True
        for a in p.parents if path not in self.modules else [p]:
            if str(a) in self.modules:
                below = p.relative_to(a).parts
                # Outputs of builds and the modules below are not part of a module.
                nested = any((a.joinpath(*below[:i]) / "tandoor.xdl").exists() for i in range(1, len(below) + 1))
                return not nested and not (below and (below[0] == "build" or below[0].startswith("."))) and self.out not in p.parents
        if path in self.above and not listed:
            return True
        return p.name in BESIDE and (str(p.parent) in self.above or str(p.parent) in self.files)


def explained(path, there, own, root):
    """Why a path that is not in the list cannot change a report."""
    p = Path(path)
    if not there and p.parent == root and f'<module name=":{p.name}"' in (own / "project.xml").read_text():
        return "a folder with the name of a module: once it is there, the list names it instead of the project's"
    if p.parent == root and p.name in (".hotspotrc", ".hotspot_compiler"):
        return "files that Java only reads when an option says so"
    if not there and any(str(p) == os.path.normpath(root / line.split("=", 1)[1]) for f in root.glob("**/*.properties")
                         if f.parent in (root, root / "gradle/wrapper") for line in f.read_text().split("\n") if "=" in line):
        return "values in property files, of which the list says whether they are there"
    if p.parent == root and p.name.isdigit():
        return "the JVM's counters, which it opens by number after going to their folder in /tmp"
    if path == str(root / "some/non/existent/path/early-access-registry.txt") and not there:
        return "flags of IntelliJ, which lint sends to a folder that does not exist"
    if own in p.parents or p == own:
        return "its own outputs"
    for name in ("LintJobs.java", "lint-jobs.log"):
        if p.name == name:
            return "its own outputs"
    if re.match(re.escape(str(SDK)) + r"/platforms/[^/]+/(data/(res|fonts)|skins|templates)(/|$)", path):
        return "resources of a platform, which package.xml stands for"
    if str(SDK / "platforms") == path:
        return "the folder of platforms, all of which are in the list"
    if JAVA in p.parents or p == JAVA or p in JAVA.parents:
        return "the JDK, which its release file stands for"
    if re.match(re.escape(str(HOME)) + r"/(\.config$|\.config/)?(\.android(/(avd|cache|analytics\.settings|cache/(api-versions|typos)-[^/]+\.bin))?)?$", path):
        return "what lint made of the lists in the SDK and in itself, and settings of the SDK's tools"
    if re.search(r"/cache/(maven-versions|maven\.google|sdk_index)(/|$)", path) and (not there or p.is_dir()):
        return "folders for what lint hears from Maven repositories, all files of which are in the list"
    if path == str(HOME / ".accessibility.properties") and not there:
        return "the JDK, which its release file stands for"
    if path.startswith((str(SDK) + "/", str(HOME) + "/")) or path in (str(SDK), str(HOME)):
        return None
    if path.startswith("/tmp/") and not there and root not in p.parents:
        return "temporary files"
    if re.match(r"/(proc|sys|dev|etc|lib|lib64|usr/lib|usr/share/(locale|zoneinfo|fonts))(/|$)", path) or re.match(r"/tmp/(hsperfdata|\.java_pid|lint|kotlin|idea|java)", path):
        return "the operating system"
    return None


def kind(path, root, plain):
    p = Path(path)
    if plain or root != p and root not in p.parents:
        return path
    parts = p.relative_to(root).parts
    if len(parts) == 1:
        return "PROJECT/" + parts[0]
    return "/".join(["PROJECT", *(x if x in ("src", "build", "res", "assets", "libs", ".tandoor") else "*" for x in parts[:-1]), "*" + p.suffix])


def audit(root, arguments, plain=False):
    command = ["tandoor", "lint", "--offline", "--once", "--json", *arguments]
    wrong, why, total = Counter(), Counter(), 0
    with TemporaryDirectory() as temp:
        traces = Path(temp).resolve() / "traces"
        traces.mkdir()
        java = shim(traces.parent, traces)
        env = {**os.environ, "TANDOOR_CACHE": "off", "JAVA_HOME": str(java)}

        def lint():
            r = subprocess.run(command, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            report = json.loads(r.stdout)
            assert "reports" in report, "lint did not run"
            return report

        first = lint()
        kept = sorted(root.glob(".tandoor/*/*/lint/kept.json"))
        print(f"{len(first['reports'])} reports, {len(kept)} kept", flush=True)
        assert len(kept) == len(first["reports"]) and kept, [w for w in first["warnings"] if "each time" in str(w)]
        for result in kept:
            for t in traces.iterdir():
                t.unlink()
            result.unlink()
            report = lint()
            assert report["reused"] == len(kept) - 1, report["reused"]
            assert report["reports"] == first["reports"], "another report under strace"
            trace, = traces.iterdir()
            inputs, seen = Inputs(root, result.parent), asked(trace, root)
            assert len(seen) > 100, "strace saw nothing"
            total += len(seen)
            for path, (there, listed, opened, line) in seen.items():
                if inputs.names(path, listed, opened):
                    continue
                reason = explained(path, there, result.parent, root)
                if reason:
                    why[reason] += 1
                else:
                    wrong[kind(path, root, plain) + (" listed" if listed else " opened" if opened and there else "" if there else " (absent)")] += 1
                    if plain:
                        print("    ", line)
            print(f"module {kept.index(result) + 1} of {len(kept)}: {len(seen)} paths", flush=True)
    print(f"{total} paths in all")
    for reason, n in why.most_common():
        print(f"{n:7} not in the list: {reason}")
    for path, n in wrong.most_common(60):
        print(f"{n:7} UNEXPLAINED {path}")
    if wrong:
        sys.exit(f"{len(wrong)} kinds of paths are neither in the list nor explained")
    print("Everything lint asked for is in the list or explained")


def main():
    if not shutil.which("strace"):
        sys.exit("needs strace")
    if sys.argv[1:]:
        return audit(Path(sys.argv[1]).resolve(), sys.argv[2:])
    from lint_keep import fixture
    with TemporaryDirectory() as folder:
        root = Path(folder).resolve() / "project"
        fixture(root)
        subprocess.run(["tandoor", "lint", "--once", "--json"], cwd=root, stdout=subprocess.DEVNULL)
        audit(root, [], plain=True)


if __name__ == "__main__":
    main()
