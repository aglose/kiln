"""Throwaway: which steps a local edit runs, and why. One engine, no Gradle."""
import json
import os
from pathlib import Path
import shutil

import local_race as race
from local_edits import Edits

CASES = ("middle-body", "low-body", "middle-signature", "low-signature")


def main():
    app, temp = os.environ["APP"], Path(os.environ["RUNNER_TEMP"])
    arm = race.prepare_projects(app, temp)["main"]
    seen = []
    plain = race.profile
    race.profile = lambda steps: seen.append(steps) or plain(steps)
    arm.warm()
    for r in (1, 2):
        arm.build("restart", r)
        arm.edits.change("app-body", 50 + r)
        arm.build("warm", r)
        # The second round of a session shows what an earlier edit in the same server changes.
        for again in (0, 10):
            for case in CASES:
                n = r + again if case.endswith("body") else (r + (3 if again else 0)) % 7
                arm.edits.change(case, n)
                row = arm.build(case.replace("-signature", " signature"), n)
                trace = Path('/tmp/apk-trace.txt')
                if trace.exists():
                    print(trace.read_text(), end='')
                    trace.unlink()
                steps = sorted(seen[-1], key=lambda s: -s["seconds"])
                print(f"@@ {app} server {r} {'again ' if again else ''}{case} {row['seconds']} steps {len(steps)}")
                for s in steps[:26 if app == 'duckduckgo' else 14]:
                    print(f"@@   {s['seconds']:8.3f} at {s.get('start', -1)} {s['step']}: {s['why'][:230]}")
        arm.build("clean", r, clean=True, same="low signature")
        shutil.rmtree(temp / f"clean-{r}")
        arm.stop()


main()
