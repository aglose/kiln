"""Profile and replay the same SDK lint invocation on the pinned public project."""
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import sys
import time

import clean_race as race
import lint_tune as tune


def describe(tool, out):
    made = race.keep(tool, out)
    found = race.lint_findings(race.KOTLINCONF, tool, json.loads(out) if tool == "tandoor" else {})
    print(tool, made, sorted(Counter(x[0] for x in found.elements()).items()))
    print("locations (total, existing)", sum(len(k[-1]) for k in found),
          sum((race.APP / dict(loc)["file"]).is_file() for k in found for loc in k[-1]))
    return found


def compare(gradle, sdk):
    print("Exact matches", sum((gradle & sdk).values()))
    print("Different", race.check(race.environment("tandoor")))
    for kind, project in (
        ("id and severity", lambda k: k[:2]),
        ("with message", lambda k: k[:3]),
        ("with path and line", lambda k: (k[:2], tuple((dict(loc)["file"], dict(loc).get("line")) for loc in k[-1]))),
        ("with all locations", lambda k: (k[:2], k[-1])),
    ):
        a, b = [Counter(map(project, found.elements())) for found in (gradle, sdk)]
        print(kind, "matches", sum((a & b).values()))


def main():
    assert race.config()[:2] == ("kotlinconf", "lint")
    race.prepare()
    for tool in race.TOOLS:
        race.fresh(tool)
        race.build(tool, False)
        race.stop_all()
    out, stats = race.clean("gradle")
    print("gradle", stats)
    race.stop_all()
    gradle = describe("gradle", out)
    race.fresh("tandoor")
    race.forget_derived()
    race.settle()
    start = time.time()
    out, stats = race.build("tandoor", True)
    root = race.APP
    split = (root / ".tandoor/debug/LintJobs.java").stat().st_mtime
    data = json.loads(out)
    assert data["reused"] == 0
    print(stats, "before", round(split-start, 3), "after", round(time.time()-split, 3))
    race.stop_all()
    sdk = describe("tandoor", out)
    compare(gradle, sdk)
    classes = {p: sha256(p.read_bytes()).digest() for p in (root / ".tandoor").rglob("*.class")}
    assert classes
    print("class files", len(classes), "JSON with warnings", sha256(out).hexdigest())
    jobs = sorted((root / ".tandoor/debug").rglob("lint/arguments"))
    assert len(jobs) == len(data["reports"]) == 1
    expected = tune.reports(jobs)
    print("input bytes", tune.size(jobs[0]), "output files", len(expected))
    home = Path(os.environ["ANDROID_HOME"]) / "cmdline-tools/24.0"
    env = race.environment("tandoor")
    os.environ.update(env)
    settings = {"control": [], "C1": ["-XX:TieredStopAtLevel=1"], "THP": ["-XX:+UseTransparentHugePages"],
                "inline": ["-XX:FreqInlineSize=70"], "C1+THP": ["-XX:TieredStopAtLevel=1", "-XX:+UseTransparentHugePages"]}
    with TemporaryDirectory() as tmp:
        folder = Path(tmp)
        for order in (settings, reversed(settings)):
            for name in order:
                config = tune.variant(at_once=1, heap=2048, extra=tune.SWEEP + settings[name])
                row = tune.replay(root, home, jobs, config, folder, folder / "log")
                assert tune.reports(jobs) == expected
                row.pop("jobs")
                print(name, row)
    assert all(sha256(p.read_bytes()).digest() == digest for p, digest in classes.items())


if __name__ == "__main__":
    try:
        main()
    except BaseException as exc:
        frame = exc.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        sys.exit(f"{type(exc).__name__} at {Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno}")
