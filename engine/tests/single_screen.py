"""Profile and replay the same SDK lint invocation on the pinned public project."""
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import sys
import time

import clean_race as race
import lint_tune as tune


def main():
    assert race.config()[:2] == ("kotlinconf", "lint")
    race.prepare()
    race.fresh("tandoor")
    race.build("tandoor", False)
    race.stop_all()
    race.fresh("tandoor")
    race.forget_derived()
    race.settle()
    start = time.time()
    out, stats = race.build("tandoor", True)
    root = race.APP
    split = (root / ".tandoor/debug/LintJobs.java").stat().st_mtime
    data = json.loads(out)
    assert data["reused"] == 0
    print(stats, race.keep("tandoor", out), "before", round(split-start, 3), "after", round(time.time()-split, 3))
    jobs = sorted((root / ".tandoor/debug").glob("*/lint/arguments"))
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


if __name__ == "__main__":
    try:
        main()
    except BaseException as exc:
        frame = exc.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        sys.exit(f"{type(exc).__name__} at {Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno}")
