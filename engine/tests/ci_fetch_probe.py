"""How long a build waits for its downloads, and for what. Only for bench/ci-fetch."""
import json, os, subprocess, sys, time
from collections import Counter
from pathlib import Path
import clean_race as race
app = os.environ["APP"]
race.prepare()
for i in range(3):
    race.fresh("tandoor"); race.wipe(race.HOME, race.STORE); race.HOME.mkdir(); race.settle()
    c = race.command("tandoor", False)
    c.remove("--json"); c.append("--steps")
    t, before = time.monotonic(), race.cpu()
    p = subprocess.Popen([str(x) for x in c], cwd=race.APP, env=race.environment("tandoor"), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    lines = []
    for line in p.stdout:
        if line.startswith("got "):
            print("TIME", app, line.strip(), "at", round(time.monotonic() - t, 2), "cpu", round(race.cpu() - before, 1), flush=True)
        lines.append(line)
    p.wait(); print("TIME", app, "whole build", round(time.monotonic() - t, 1), "exit", p.returncode, flush=True)
    race.stop_all()
if app == race.KOTLINCONF: print("".join(lines[-60:]))
sizes = sorted(((sum(f.stat().st_size for f in d.iterdir()), next(d.iterdir()).name) for d in (race.STORE / "files").iterdir()), reverse=True)
print("TIME", app, len(sizes), "files", sum(s for s, _ in sizes) / 1e6, "MB; largest", [(round(s / 1e6, 1), n) for s, n in sizes[:14]])
