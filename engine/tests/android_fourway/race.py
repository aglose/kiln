#!/usr/bin/env python3
"""Race build tools on the shared Android app. README.md has the fixture, the jobs and the adapter interface."""
import argparse
from contextlib import suppress
import hashlib
import importlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
from statistics import median
import struct
import subprocess
import time
from xml.etree import ElementTree
from zipfile import ZipFile

from fixture import BUILD_TOOLS, KOTLIN, LEVELS, TEST_CLASS, Edits, descriptor, generate, marker, stage

JOBS = ("clean", "restart", "unchanged", "app-string", "undo", "middle-string", "low-string", "app-signature", "middle-signature",
        "low-signature", "compose-string", "resource-value", "new-resource", "manifest", "branch-return", "test")
LABELS = {"clean": "Clean build", "app-string": "App string", "branch-return": "Branch return", "resource-value": "Resource value",
          "new-resource": "New resource"}
DEX = r"classes\d*\.dex"


class Wrong(Exception):
    """A build that failed or returned the wrong result. It is never a time."""


# ---- checks, outside the timer

def dex_strings_and_calls(data):
    """All strings of a dex file, and (class, method, parameter types) of every method it defines or calls."""
    def table(offset):
        return struct.unpack_from("<II", data, offset)

    strings = []
    count, start = table(0x38)
    for (at,) in struct.iter_unpack("<I", data[start:start + 4 * count]):
        while data[at] & 0x80:  # Skip the length.
            at += 1
        strings.append(data[at + 1:data.index(0, at + 1)])
    count, start = table(0x40)
    types = [strings[n] for (n,) in struct.iter_unpack("<I", data[start:start + 4 * count])]
    count, start = table(0x48)
    protos = []
    for _, _, at in struct.iter_unpack("<III", data[start:start + 12 * count]):
        size = struct.unpack_from("<I", data, at)[0] if at else 0
        protos.append(tuple(types[n] for n in struct.unpack_from(f"<{size}H", data, at + 4)) if at else ())
    count, start = table(0x58)
    calls = {(types[owner], strings[name], protos[proto]) for owner, proto, name in struct.iter_unpack("<HHI", data[start:start + 8 * count])}
    return set(strings), calls


def has(data, text):
    return text.encode() in data or text.encode("utf-16le") in data


def check_apk(apk, expected, signatures):
    """`expected` maps each edit point to its current revision, `signatures` each level. Older text or callers fail."""
    strings, calls = set(), set()
    with ZipFile(apk) as z:
        for name in z.namelist():
            if re.fullmatch(DEX, name):
                s, c = dex_strings_and_calls(z.read(name))
                strings |= s
                calls |= c
        table, manifest = z.read("resources.arsc"), z.read("AndroidManifest.xml")
    for job in ("app-string", "middle-string", "low-string", "compose-string"):
        text = marker(job, 0).rsplit("_", 2)[0].encode()
        found = sorted(s.decode() for s in strings if s.startswith(text))
        if found != [marker(job, expected[job])]:
            raise Wrong(f"{job}: dex has {found}, not {marker(job, expected[job])}")
    for level, module in LEVELS.items():
        owner, want = f"Lrace/{module}/MessageKt;".encode(), descriptor(signatures[level]).encode()
        found = {types[0] for cls, name, types in calls if cls == owner and name in (b"message", b"message$default")}
        if found != {want}:
            raise Wrong(f"{level} signature: dex has {found}, not {want}")
    if not has(table, marker("resource-value", expected["resource-value"])):
        raise Wrong("stale resource value")
    if expected["new-resource"] and not has(table, marker("new-resource", expected["new-resource"])):
        raise Wrong("missing new resource")
    if not has(manifest, marker("manifest", expected["manifest"])):
        raise Wrong("stale manifest")


def check_test(path, output, revision):
    """Exactly the edited test ran and passed."""
    want = [(TEST_CLASS, f"revision{revision}")]
    if path is None:
        if f"revision{revision}" not in output or TEST_CLASS.rsplit(".", 1)[1] not in output:
            raise Wrong("the output does not name the test")
        return
    files = [path] if path.is_file() else sorted(path.rglob("TEST-*.xml"))
    cases = [c for f in files for c in ElementTree.parse(f).iter("testcase")]
    found = [(c.get("classname"), c.get("name").removesuffix("()")) for c in cases
             if not any(c.find(tag) is not None for tag in ("failure", "error", "skipped"))]
    if found != want or len(cases) != 1:
        raise Wrong(f"tests {found}, not {want}")


def content(apk):
    """What is in the APK, without order and signature."""
    with ZipFile(apk) as z:
        return {i.filename: i.CRC for i in z.infolist() if not i.filename.startswith("META-INF/")}


# ---- one tool

class Arm:
    def __init__(self, tool, work, env, caches, log, pause):
        self.pause = pause
        # "gradle:project" is gradle.py with the setting "project", as an arm of its own.
        module, _, setting = tool.partition(":")
        folder = work / tool.replace(":", "-")
        self.root = folder / "app"
        # A private home for the daemon's socket, so that no other session can share or stop it.
        runtime = folder / "run"
        runtime.mkdir(parents=True, mode=0o700)
        self.env = dict(env, XDG_RUNTIME_DIR=str(runtime), RACE_SETTING=setting)
        generate(self.root)
        stage(self.root, caches)
        self.edits = Edits(self.root)
        self.tool, self.log = tool, log
        self.adapter = importlib.import_module(module).prepare(self.root, self.env)
        self.state = dict.fromkeys(("app-string", "middle-string", "low-string", "compose-string", "resource-value", "new-resource", "manifest"), 0)
        self.signatures = dict.fromkeys(LEVELS, 0)
        self.verified, self.edited = set(), False

    def change(self, job, revision):
        self.edited = True
        self.edits.change(job, revision)
        if job.endswith("-signature"):
            self.signatures[job.split("-")[0]] = revision
        elif job != "test":
            self.state[job] = revision

    def execute(self, argv, timeout=1800):
        start = time.monotonic()
        done = subprocess.run(argv, cwd=self.root, env=self.env, capture_output=True, text=True, errors="replace", timeout=timeout)
        return time.monotonic() - start, done

    def build(self, job, revision=0):
        if self.edited:
            # A tool may learn of an edit from the system's file events, which come late on a busy machine.
            time.sleep(self.pause)
            self.edited = False
        load = os.getloadavg()[0]
        seconds, done = self.execute(self.adapter.command(job))
        with self.log.open("a") as log:
            log.write(f"\n==== {self.tool} {job} {revision} {seconds:.3f}s\n{done.stdout[-6000:]}\n{done.stderr[-6000:]}\n")
        if done.returncode:
            raise Wrong(f"{self.tool} {job} failed: {(done.stderr or done.stdout)[-1500:]}")
        row = dict(seconds=round(seconds, 4), load=round(load, 2))
        if job == "test":
            xml = getattr(self.adapter, "test_xml", None)
            check_test(xml and xml(), done.stdout + done.stderr, revision)
        else:
            apk = self.adapter.apk()
            check_apk(apk, self.state, self.signatures)
            row["apk_sha256"] = hashlib.sha256(apk.read_bytes()).hexdigest()
            self.verify(apk, row["apk_sha256"])
        if hasattr(self.adapter, "steps"):
            row["steps"] = self.adapter.steps(done.stdout)
        print(f"{self.tool:14} {job:17} {seconds:8.3f}s  load {load:.1f}", flush=True)
        return row

    def verify(self, apk, digest):
        if digest not in self.verified:
            jar = Path(self.env["ANDROID_HOME"]) / "build-tools" / BUILD_TOOLS / "lib/apksigner.jar"
            subprocess.run([Path(self.env["JAVA_HOME"]) / "bin/java", "-jar", jar, "verify", "--min-sdk-version", "24", apk],
                           check=True, capture_output=True)
            self.verified.add(digest)

    def stop(self):
        _, done = self.execute(self.adapter.stop(), 120)
        if done.returncode:
            raise Wrong(f"{self.tool} did not stop: {done.stderr[-500:]}")
        # Let its compilers leave, so that they do not slow the next start.
        time.sleep(2)

    def warm(self):
        """Resolve, build everything and the test, then the offline commands that the race uses."""
        self.build("prime")
        self.build("test")
        if hasattr(self.adapter, "offline"):
            self.adapter.offline = True
        self.build("prime")
        self.build("test")

    def session(self, revision, jobs=JOBS):
        """All jobs once. The edits add up, and no revision returns in a later round."""
        unsupported = getattr(self.adapter, "unsupported", {})
        rows = {}

        def timed(job):
            if job in jobs and job not in unsupported:
                rows[job] = self.build(job, revision)

        self.stop()
        timed("restart")
        # One edit without a time warms the compilers after the restart.
        hot = 100 + revision
        self.change("app-string", hot)
        before = self.build("warm", revision)
        timed("unchanged")
        if "unchanged" in rows and rows["unchanged"]["apk_sha256"] != before["apk_sha256"]:
            raise Wrong("an unchanged build changed the APK")
        original = content(self.adapter.apk())

        self.change("app-string", 200 + revision)
        timed("app-string")
        self.change("app-string", hot)
        timed("undo")
        if "undo" in rows and content(self.adapter.apk()) != original:
            raise Wrong("undo gave another APK")
        if "branch-return" in jobs and "branch-return" not in unsupported:
            # A branch with other Kotlin and resources was built before. Leave it, build, and come back.
            value = self.state["resource-value"]
            self.branch(300 + revision, 300 + revision)
            self.build("branch", revision)
            there = content(self.adapter.apk())
            self.branch(hot, value)
            self.build("branch", revision)
            self.branch(300 + revision, 300 + revision)
            timed("branch-return")
            if content(self.adapter.apk()) != there:
                raise Wrong("returning to a branch gave another APK")
        for job in JOBS[JOBS.index("middle-string"):JOBS.index("branch-return")]:
            if job in jobs:
                self.change(job, revision)
                timed(job)
        if "test" in jobs:
            self.change("test", revision)
            timed("test")
        if "clean" in jobs:
            self.build("prime", revision)
            edited = content(self.adapter.apk())
            self.adapter.clean()
            with suppress(FileNotFoundError):
                if self.adapter.apk().exists():
                    raise Wrong("the clean build would find the old APK")
            timed("clean")
            clean = content(self.adapter.apk())
            if clean != edited:
                # Byte for byte is Tandoor's promise only. For the others it is recorded.
                names = sorted(n for n in clean.keys() | edited.keys() if clean.get(n) != edited.get(n))
                if self.tool == "tandoor":
                    raise Wrong(f"the clean APK differs in {names[:5]}")
                rows["clean"]["differs_from_incremental"] = len(names)
        return rows

    def branch(self, text, value):
        self.change("app-string", text)
        self.change("resource-value", value)


# ---- report

def order(tools, index):
    """Each tool starts a round in turn, and every second turn runs backwards."""
    shift = index % len(tools)
    turned = tools[shift:] + tools[:shift]
    return turned if index // len(tools) % 2 == 0 else turned[::-1]


def medians(rounds, tools):
    return {job: {t: round(median(r[t][job]["seconds"] for r in rounds), 4) if all(job in r.get(t, {}) for r in rounds) else None
                  for t in tools} for job in JOBS if any(job in r.get(t, {}) for r in rounds for t in tools)}


def table(result, tools, ours="tandoor"):
    """Markdown with the jobs that Tandoor loses first, the worst ratio at the top."""
    def ratio(job):
        others = [s for t, s in result[job].items() if t != ours and s is not None]
        mine = result[job].get(ours)
        return mine / min(others) if mine and others else 0

    lines = ["| Job | " + " | ".join(f"{t} s" for t in tools) + f" | {ours} / fastest other |", "|---|" + "---:|" * (len(tools) + 1)]
    for job in sorted(result, key=ratio, reverse=True):
        cells = [f"{result[job][t]:.3f}" if result[job][t] is not None else "not supported" for t in tools]
        value = ratio(job)
        lines.append(f"| {LABELS.get(job, job.replace('-', ' ').capitalize())} | " + " | ".join(cells)
                     + f" | {f'{value:.2f}' + (' **loss**' if value > 1 else '') if value else '–'} |")
    return "\n".join(lines)


def environment(args):
    env = dict(os.environ, RACE_THREADS=str(args.threads), TANDOOR_THREADS=str(args.threads), TANDOOR_CACHE="off")
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL", "JAVA_TOOL_OPTIONS", "GRADLE_OPTS"):
        env.pop(name, None)
    home = Path(env["JAVA_HOME"])
    env["PATH"] = f"{home / 'bin'}{os.pathsep}{env['PATH']}"
    version = subprocess.run([home / "bin/java", "-version"], capture_output=True, text=True, check=True).stderr.splitlines()[0]
    if '"21' not in version:
        raise SystemExit("set JAVA_HOME to JDK 21")
    env.setdefault("TANDOOR_STORE", str(Path.home() / ".cache/tandoor"))
    env.setdefault("BAZEL_REPOSITORY_CACHE", str(args.work.parent / "bazel-repositories"))
    for variable in {tool.split(":")[0].upper() for tool in args.tools}:
        if not shutil.which(env.get(variable, "")):
            raise SystemExit(f"set {variable} to its executable")
    return env, version


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tools", type=lambda s: s.split(","), default=["tandoor", "gradle", "bazel"])
    parser.add_argument("--jobs", type=lambda s: s.split(","), default=list(JOBS))
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--first", type=int, default=1, help="number of the first round, to add rounds to an existing --work")
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--pause", type=float, default=1, help="seconds between an edit and its build, for every tool, not timed")
    parser.add_argument("--work", type=Path, required=True, help="a new folder; it stays, delete it yourself")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--timing-lock", type=Path, help="a folder that exists while anybody on this machine measures")
    args = parser.parse_args()
    if set(args.jobs) - set(JOBS):
        parser.error(f"jobs are {', '.join(JOBS)}")
    args.work = args.work.resolve()
    env, java = environment(args)
    caches = [Path(env["TANDOOR_STORE"]), Path.home() / ".cache/tandoor", Path(env.get("GRADLE_USER_HOME") or Path.home() / ".gradle")]
    args.work.mkdir(parents=True)
    log = args.work / "builds.log"
    arms, rounds, failures = {}, [], []
    try:
        for tool in args.tools:
            arms[tool] = Arm(tool, args.work, env, caches, log, args.pause)
            arms[tool].warm()
            arms[tool].stop()
        for index in range(args.rounds):
            revision, rows = args.first + index, {}
            rounds.append(rows)
            for tool in order(args.tools, index):
                with held(args.timing_lock):
                    try:
                        rows[tool] = arms[tool].session(revision, args.jobs)
                    except (Wrong, subprocess.SubprocessError) as error:
                        failures.append(dict(round=revision, tool=tool, error=str(error)[:2000]))
                        print("FAILED", failures[-1], flush=True)
                    finally:
                        arms[tool].stop()
            write_report(args, arms, rounds, failures, java)
    finally:
        for arm in arms.values():
            arm.execute(arm.adapter.stop(), 120)
    if failures:
        raise SystemExit(f"{len(failures)} sessions failed")


class held:
    """The machine's timing lock, for one tool's session at a time."""

    def __init__(self, path):
        self.path = path

    def __enter__(self):
        while self.path:
            try:
                self.path.mkdir()
                (self.path / "owner").write_text("bazel-android\n")
                return
            except FileExistsError:
                time.sleep(5)

    def __exit__(self, *_):
        if self.path:
            shutil.rmtree(self.path)


def write_report(args, arms, rounds, failures, java):
    complete = [r for r in rounds if all(t in r for t in args.tools)]
    result = medians(complete, args.tools) if complete else {}
    text = table(result, args.tools) if result else "no complete round"
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(dict(
        platform=platform.platform(), machine=platform.machine(), cpus=os.cpu_count(), threads=args.threads, pause=args.pause, java=java, kotlin=KOTLIN,
        tools=args.tools, complete_rounds=len(complete), median_seconds=result, failures=failures,
        config={t: getattr(a.adapter, "config", {}) for t, a in arms.items()},
        commands={t: {j: [c.replace(str(args.work), "$WORK").replace(str(Path.home()), "~") for c in a.adapter.command(j)] for j in ("build", "test")}
                  for t, a in arms.items()},
        unsupported={t: getattr(a.adapter, "unsupported", {}) for t, a in arms.items()}, rounds=rounds), indent=1) + "\n")
    print(text, flush=True)
    if os.getenv("GITHUB_STEP_SUMMARY"):
        Path(os.environ["GITHUB_STEP_SUMMARY"]).write_text(text + "\n")


if __name__ == "__main__":
    main()
