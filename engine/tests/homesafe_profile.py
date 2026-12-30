"""Profile clean HomeSafe debug APKs from a trusted revision supporting both builders.

Use a release tandoor in PATH, JDK 21, ANDROID_HOME and pre-warmed dependency
stores. Run offline without build-output caches. Only tracked files from the
pinned revision are exported. No simulator, local properties or release keys.

    python3 -B engine/tests/homesafe_profile.py /path/to/HomeSafe --rounds 4

Use an idle machine. Times include command startup and exclude checkout and APK
inspection. Task durations overlap and Gradle artifact transforms are not tasks.
The two sets of task names differ, so compare wall times across builders and
use task sums to investigate changes within each builder.
"""
import argparse
from collections import Counter
from hashlib import sha256
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import re
import shutil
from statistics import median
from tempfile import TemporaryDirectory
import time

from homesafe import Blocked, compare, run

# Last commit before HomeSafe removed the Gradle Android application.
REVISION = "5c903fafb2c5d3898e03519ec8501ad559c2d217"
COMMANDS = {
    "gradle": ["./gradlew", "--offline", "--no-daemon", "--no-scan", "--no-build-cache",
               "--max-workers=2", "--profile", ":androidApp:assembleDebug"],
    "tandoor": ["tandoor", "build", ":androidApp", "--variant", "debug", "--once",
                "--locked", "--offline", "--json"],
}


class GradleTasks(HTMLParser):
    """Read only individual task rows, excluding project and phase subtotals."""

    def __init__(self):
        super().__init__()
        self.row = []
        self.cell = None
        self.totals = Counter()

    def handle_starttag(self, tag, attrs):
        if tag == "tr":
            self.row = []
        elif tag == "td":
            self.cell = ""

    def handle_data(self, data):
        if self.cell is not None:
            self.cell += data

    def handle_endtag(self, tag):
        if tag == "td" and self.cell is not None:
            self.row.append(self.cell.strip())
            self.cell = None
        if tag != "tr" or len(self.row) != 3 or self.row[2] == "(total)" or not self.row[0].startswith(":"):
            return
        task = self.row[0].split(":")[-1].lower()
        match = re.fullmatch(r"(?:(\d+)m\s*)?(\d+(?:[.,]\d+)?)s", self.row[1])
        if not match:
            raise Blocked("unrecognized Gradle task duration")
        seconds = 60 * int(match[1] or 0) + float(match[2].replace(",", "."))
        kind = next((k for k in ("ksp", "javac", "dex", "manifest", "resource", "package", "compile")
                     if k in task), "other")
        self.totals[kind] += seconds


def gradle_steps(root):
    profiles = list((root / "build/reports/profile").glob("profile-*.html"))
    if len(profiles) != 1:
        raise Blocked("expected one Gradle profile")
    parser = GradleTasks()
    parser.feed(profiles[0].read_text())
    parser.close()
    if not parser.totals:
        raise Blocked("no Gradle task durations")
    return {key: round(value, 3) for key, value in parser.totals.items()}


def steps(report):
    # Parallel steps overlap. These are sums of step durations, never wall time.
    totals = Counter()
    for row in report["steps"]:
        kind = row["step"].partition(" ")[2]
        totals[kind] += row["seconds"]
    return {key: round(value, 3) for key, value in totals.items()}


def profile(source, rounds):
    if rounds < 1:
        raise ValueError("expected at least one round")
    env = {k: os.environ[k] for k in ("HOME", "PATH", "JAVA_HOME", "ANDROID_HOME", "LANG",
                                      "TANDOOR_CMDLINE_TOOLS", "TANDOOR_STORE", "GRADLE_USER_HOME")
           if k in os.environ}
    env.update(TANDOOR_THREADS="2", TANDOOR_HEAP="4g", TANDOOR_CACHE="off", TANDOOR_STRICT_IMPORT="1")
    env["PATH"] = str(Path(env["JAVA_HOME"]) / "bin") + os.pathsep + env["PATH"]
    binary = shutil.which("tandoor", path=env["PATH"])
    if not binary:
        raise Blocked("tandoor not found")
    samples = []
    for index in range(rounds):
        with TemporaryDirectory() as directory:
            work = Path(directory).resolve()
            archive = work / "source.tar"
            run(source, env, ["git", "archive", "-o", archive, REVISION], "export revision")
            apks = {}
            for name in list(COMMANDS)[::1 if index % 2 == 0 else -1]:
                root = work / name
                root.mkdir()
                run(root, env, ["tar", "-xf", archive], "unpack revision")
                lock = (root / "tandoor.lock").read_bytes()
                load = os.getloadavg()[0]
                start = time.monotonic()
                output = run(root, env, COMMANDS[name], name)
                elapsed = time.monotonic() - start
                sample = dict(tool=name, round=index + 1, seconds=round(elapsed, 3), load_1min=load)
                if name == "gradle":
                    candidates = list((root / "androidApp/build/outputs/apk/debug").glob("*.apk"))
                    if len(candidates) != 1:
                        raise Blocked("expected one Gradle APK")
                    apks[name] = candidates[0]
                    sample["summed_step_seconds"] = gradle_steps(root)
                else:
                    report = json.loads(output)
                    apk = root / ".tandoor/debug/androidApp/androidApp-debug.apk"
                    if (report.get("signed") is not True or report.get("ok") is not True
                            or root / report["apk"] != apk or apk.resolve(strict=True) != apk
                            or (root / "tandoor.lock").read_bytes() != lock):
                        raise Blocked("unexpected locked build output")
                    apks[name] = apk
                    sample["summed_step_seconds"] = steps(report)
                sample["apk_sha256"] = sha256(apks[name].read_bytes()).hexdigest()
                samples.append(sample)
            compare(apks["gradle"], apks["tandoor"], env)
    return dict(revision=REVISION, commands=COMMANDS, samples=samples,
                binary_sha256=sha256(Path(binary).read_bytes()).hexdigest(),
                median_seconds={name: median(s["seconds"] for s in samples if s["tool"] == name)
                                for name in COMMANDS})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--rounds", type=int, default=4)
    args = parser.parse_args()
    try:
        print(json.dumps(profile(args.source.resolve(), args.rounds), indent=2))
    except Blocked as error:
        raise SystemExit(str(error))
