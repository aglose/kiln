#!/usr/bin/env python3
"""Race Tandoor, Gradle, Bazel and Buck2 on two Kotlin/JVM projects. See ../KOTLINCONF.md."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
import time
from zipfile import ZipFile

from kotlinconf_core import REVISION, digest
from kotlinconf_fourway.bazel import BAZEL, RULES_KOTLIN, Bazel
from kotlinconf_fourway.buck import Buck2
from kotlinconf_fourway.fixture import CLEAN, COLD, JUNIT, KOTLIN, WARM, generate
from kotlinconf_fourway.inputs import libraries
from kotlinconf_fourway.native import Gradle, Tandoor

SETTLE = 0.5
TOOLS = {t.name: t for t in (Tandoor, Gradle, Bazel, Buck2)}


def order(names, index):
    """Every tool is first, second, third and fourth equally often in as many rounds as there are tools."""
    offset = index % len(names)
    return names[offset:] + names[:offset]


def classes(path):
    if path.is_dir():
        return {f.relative_to(path).as_posix(): f.read_bytes() for f in path.rglob("*.class")}
    with ZipFile(path) as z:
        return {n: z.read(n) for n in z.namelist() if n.endswith(".class")}


def compiled(tool, job):
    return {m: classes(tool.classes(m, job)) for m in tool.project.closure(tool.project.target(job))}


def verify(job, files, expected):
    """Every marker of the edit has to be in the class that it belongs to."""
    for module, name, marker in expected:
        if module in files and marker not in files[module].get(name, b""):
            raise ValueError(f"{job}: {module} has no {marker.decode()} in {name}")


def fingerprint(files, metadata_only):
    """One digest for all classes but those whose metadata may differ, and one for these."""
    flat = {f"{m}/{n}": data for m, names in files.items() for n, data in names.items()}
    special = {k: v for k, v in flat.items() if k.split("/", 1)[1] in metadata_only}
    return digest({k: v for k, v in flat.items() if k not in special}), digest(special), len(flat)


class Race:
    def __init__(self, args, work, env):
        self.args, self.work, self.env = args, work, env
        self.samples, self.seen = [], {}
        self.names = args.tools
        self.lock_file = None

    @contextmanager
    def quiet(self):
        """Hold --lock, for a machine where others measure too. Nothing of a build runs while waiting."""
        if not self.args.lock:
            yield
            return
        while True:
            try:
                self.args.lock.mkdir()
                break
            except FileExistsError:
                time.sleep(2)
        start = time.monotonic()
        try:
            (self.args.lock / "owner").write_text("jvm-fourway\n")
            yield
        finally:
            print(f"Held the lock for {time.monotonic() - start:.0f} s", flush=True)
            shutil.rmtree(self.args.lock)

    def create(self, name, root):
        """A fresh project with the original sources. Only the first one for Tandoor has been built, to lock its libraries."""
        root.mkdir(parents=True)
        project, edits = generate(self.args.fixture, root, self.args.source)
        tool = TOOLS[name](project, edits, root, self.env, self.args.threads)
        if name == "tandoor":
            tool.prepare(self.lock_file)
        elif name == "gradle":
            tool.prepare(self.args.source)
        else:
            used = sorted({x for m in project.modules for x in m.libraries} | {JUNIT})
            tool.prepare(libraries(root, used, self.lock_file, self.args.store))
        return tool

    def run(self, tool, command):
        start = time.perf_counter()
        proc = subprocess.run([str(c) for c in command], cwd=tool.root, env=self.env, text=True,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        seconds = time.perf_counter() - start
        if proc.returncode:
            raise RuntimeError(f"{tool.name}: {command} failed\n{proc.stdout[-4000:]}")
        return seconds, proc.stdout

    def build(self, tool, job, expected=(), revision=None):
        """Run the command of a job. Returns the time and what the classes look like."""
        # Nobody types and builds in the same moment.
        time.sleep(SETTLE)
        load = os.getloadavg()[0]
        seconds, output = self.run(tool, tool.command(job))
        steps = tool.check(job, output)
        files = compiled(tool, job)
        try:
            verify(job, files, expected)
        except ValueError as e:
            raise ValueError(f"{tool.name}: {e}\n{output[-4000:]}") from e
        if job == "test" and tool.tests() != [f"revision{revision}"]:
            raise ValueError(f"{tool.name}: ran {tool.tests()} and not revision{revision}")
        return dict(seconds=round(seconds, 4), load_1min=round(load, 2), steps=steps), fingerprint(files, tool.project.metadata_only)

    def record(self, tool, job, index, row, prints):
        """Compare the classes with those of the other tools after the same edits."""
        same, special, count = prints
        group = tool.name in ("tandoor", "gradle")
        for key, value in (((index, job), (same, count)), ((index, job, group), special)):
            if self.seen.setdefault(key, value) != value:
                raise ValueError(f"{tool.name}: other classes than the tools before it, {job} in round {index}")
        self.samples.append(dict(tool=tool.name, job=job, round=index, classes=count, sha256=same, **row))
        print(f"{tool.name:8} {index:2} {job:14} {row['seconds']:8.3f} s  load {row['load_1min']}", flush=True)

    def warm(self, tool, index, keep=True):
        """One round of edits with the server and its compilers running. The sources keep what the round did."""
        edits, jobs, n = tool.edits, tool.project.jobs, index * 10
        self.build(tool, "body", edits.body(n))
        for job in (j for j in WARM if j in jobs):
            before = None
            if job == "unchanged":
                expected = ()
            elif job == "undo":
                expected = edits.body(self.undo)
            elif job == "branch":
                _, before = self.build(tool, "body")
                other, back = edits.branch(n + 2)
                self.build(tool, "branch", other)
                expected = back()
            elif job == "signature":
                expected = edits.signature(2 * index - 1)
            elif job == "signature-low":
                expected = edits.signature_low(2 * index)
            else:
                if job == "body":
                    self.undo, (_, self.before) = edits.value, self.build(tool, "body")
                expected = getattr(edits, job.replace("-", "_"))(n + {"body": 1, "test": 3}.get(job, 4))
            row, prints = self.build(tool, job, expected, n + 3)
            if job in ("undo", "branch") and prints != (before or self.before):
                raise ValueError(f"{tool.name}: {job} did not return to the earlier classes")
            if keep:
                self.record(tool, job, index, row, prints)

    def cold(self, tool, index):
        # The last command may have been a test, which does not make everything that a build does.
        self.build(tool, "body")
        for job in COLD:
            self.run(tool, tool.stop())
            # Far from the numbers of the warm rounds.
            expected = tool.edits.body(500 + index) if job == "cold-edit" else ()
            self.record(tool, job, index, *self.build(tool, "body", expected))

    def clean(self, index):
        """Build fresh checkouts, in which only a module that nobody uses has been built."""
        with TemporaryDirectory(prefix="clean-", dir=self.work) as temp:
            tools = {}
            try:
                for name in order(self.names, index - 1):
                    for job in CLEAN:
                        root = Path(temp).resolve() / job / name
                        # Buck2 compiles its Kotlin worker in every project, for minutes. Copy one that has done so.
                        tools[name, job] = self.copy(self.bootstrapped(), root) if name == "buck2" else self.create(name, root)
                with self.quiet():
                    for name in order(self.names, index - 1):
                        # Cold first: stopping a Gradle server stops those of all projects.
                        for job in CLEAN:
                            tool = tools[name, job]
                            self.build(tool, "prime")
                            if job == "clean-cold":
                                self.run(tool, tool.stop())
                            self.record(tool, job, index, *self.build(tool, job))
                            self.run(tool, tool.stop())
            finally:
                for tool in tools.values():
                    self.run(tool, tool.stop())

    def bootstrapped(self):
        root = self.work / "buck2-bootstrapped"
        if not root.exists():
            self.template = self.create("buck2", root)
            try:
                self.build(self.template, "prime")
            finally:
                self.run(self.template, self.template.stop())
        return self.template

    def copy(self, tool, root):
        root.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["cp", *(["-cRp"] if platform.system() == "Darwin" else ["-a", "--reflink=auto"]), tool.root, root], check=True)
        # A new function in the unused module, so that building it starts a compiler here as it does for the others.
        with next((root / tool.project["prime"].main).glob("*.kt")).open("a") as f:
            f.write("\nfun copied() = 1\n")
        return type(tool)(tool.project, tool.edits, root, self.env, self.args.threads)

    def race(self):
        tools, sessions = {}, {}
        # Bazel and Buck2 get the libraries that Tandoor has locked, so its project always comes first.
        tandoor = self.create("tandoor", self.work / "tandoor")
        self.lock_file = tandoor.root / "tandoor.lock"
        try:
            for name in self.names:
                tools[name] = tandoor if name == "tandoor" else self.create(name, self.work / name)
            # Without the folders of this machine, for a report that others may read.
            commands = {name: [Path(t.command("")[0]).name] + [str(c).replace(str(t.root), "$PROJECT") for c in t.command("")[1:]]
                        for name, t in tools.items()}
            baseline = None
            for name, tool in tools.items():
                print(f"Warming {name}", flush=True)
                for command in tool.downloads():
                    self.run(tool, command)
                # Twice: Gradle saves its configuration for each command in the first run and reuses it in the next.
                for job in ("prime", "clean-warm", "body", "test") * 2:
                    self.run(tool, tool.command(job))
                for step in range(1, 1 + self.args.warmup):
                    self.build(tool, "body", tool.edits.body(900 + step))
                _, prints = self.build(tool, "body", tool.edits.body(0))
                if baseline is None:
                    baseline = prints
                if prints[0] != baseline[0]:
                    raise ValueError(f"{name}: other classes than {self.names[0]} before any edit")
            report = dict(commands=commands, baseline=baseline)
            for tool in tools.values():
                # The first job of each kind takes some compilers ten times as long as the next one.
                self.warm(tool, self.args.rounds + 1, keep=False)
            for index in range(1, self.args.rounds + 1):
                with self.quiet():
                    for name in order(self.names, index - 1):
                        self.warm(tools[name], index)
            for index in range(1, self.args.rounds + 1):
                with self.quiet():
                    for name in order(self.names, index - 1):
                        self.cold(tools[name], index)
        finally:
            for tool in {"tandoor": tandoor, **tools}.values():
                self.run(tool, tool.stop())
        for index in range(1, self.args.rounds + 1):
            self.clean(index)
        return report


def table(samples):
    """Medians by job and tool."""
    values = {}
    for row in samples:
        values.setdefault(row["job"], {}).setdefault(row["tool"], []).append(row["seconds"])
    return {job: {tool: round(median(v), 4) for tool, v in tools.items()} for job, tools in values.items()}


def losses(medians):
    """Jobs where another tool is faster than Tandoor, with the fastest one."""
    result = []
    for job, tools in medians.items():
        best = min(tools, key=tools.get)
        if "tandoor" in tools and best != "tandoor":
            result.append(dict(job=job, tandoor=tools["tandoor"], best=best, seconds=tools[best]))
    return sorted(result, key=lambda x: x["seconds"] - x["tandoor"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="clone of JetBrains/kotlinconf-app at the pinned commit")
    parser.add_argument("--fixture", choices=("core", "modules"), default="core")
    parser.add_argument("--tools", type=lambda x: x.split(","), default=list(TOOLS))
    parser.add_argument("--rounds", type=int, choices=range(1, 31), default=5)
    parser.add_argument("--warmup", type=int, default=5, help="untimed edits before one untimed round of all jobs")
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--offline", action="store_true", help="also set up without the network")
    parser.add_argument("--lock", type=Path, help="folder to create while measuring and to remove afterwards")
    parser.add_argument("--tandoor", type=Path, default=os.getenv("TANDOOR") or
                        Path(__file__).resolve().parents[1] / "target/release/tandoor")
    parser.add_argument("--store", type=Path, default=os.getenv("TANDOOR_STORE") or Path.home() / ".cache/tandoor")
    parser.add_argument("--work", type=Path, help="folder for the temporary projects")
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.source, args.store, args.tandoor = args.source.resolve(), args.store.resolve(), args.tandoor.resolve()
    if unknown := set(args.tools) - set(TOOLS):
        parser.error(f"unknown tools {unknown}")
    revision = subprocess.check_output(["git", "-C", args.source, "rev-parse", "HEAD"], text=True).strip()
    if revision != REVISION or subprocess.check_output(["git", "-C", args.source, "status", "--porcelain"], text=True):
        parser.error(f"check out {REVISION} without changes")
    env = dict(os.environ, TANDOOR=str(args.tandoor), TANDOOR_STORE=str(args.store), TANDOOR_CACHE="off",
               TANDOOR_THREADS=str(args.threads))
    for key in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL", "RACE_OFFLINE"):
        env.pop(key, None)
    if args.offline:
        env["RACE_OFFLINE"] = "1"
    java = Path(env.get("JAVA_HOME") or "") / "bin/java"
    version = subprocess.check_output([java, "-version"], stderr=subprocess.STDOUT, text=True) if java.is_file() else ""
    if 'version "21' not in version:
        parser.error("set JAVA_HOME to JDK 21")
    env["PATH"] = str(java.parent) + os.pathsep + env["PATH"]
    for key, executable in [("BAZEL", "bazelisk"), ("BUCK2", "buck2")]:
        if executable.replace("isk", "") in args.tools:
            env[key] = shutil.which(env.get(key) or executable) or parser.error(f"install {executable} or set {key}")
    report = dict(fixture=args.fixture, revision=REVISION, jdk=version.splitlines()[0], platform=platform.platform(),
                  cpu_count=os.cpu_count(), threads=args.threads, kotlin=KOTLIN, gradle="9.9.1", bazel=BAZEL,
                  rules_kotlin=RULES_KOTLIN, tandoor_sha256=hashlib.sha256(args.tandoor.read_bytes()).hexdigest(),
                  rounds=args.rounds, samples=[])
    if "buck2" in args.tools:
        report["buck2"] = subprocess.check_output([env["BUCK2"], "--version"], env=env, text=True).strip()
    with TemporaryDirectory(prefix="jvm-fourway-", dir=args.work) as temp:
        race = Race(args, Path(temp).resolve(), env)
        report["samples"] = race.samples
        try:
            report |= race.race()
        finally:
            # Keep the rounds of a race that broke off.
            report["median_seconds"] = table(race.samples)
            report["losses"] = losses(report["median_seconds"])
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(json.dumps(report, indent=1) + "\n")
    print(json.dumps(report["median_seconds"], indent=1))
    print("Tandoor loses:", json.dumps(report["losses"], indent=1))


if __name__ == "__main__":
    main()
