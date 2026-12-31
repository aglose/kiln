"""Clean lint, downloads only. Never publish project data."""
from hashlib import sha256
import json
import os
from pathlib import Path
import sys
import time
from threading import Event, Thread

import clean_race as race


def snapshot(paths):
    return {p: sha256(p.read_bytes()).digest() for p in paths if p.is_file()}


def run():
    app, case, *_ = race.config()
    runner = int(os.environ["RUNNER_INDEX"])
    assert case == "lint"
    first = sys.argv[1] == "screen"
    metrics = Path("metrics.json")
    if first:
        race.prepare()
        race.fresh("tandoor")
        race.build("tandoor", False)
        race.stop_all()
    proof = race.RACE / "output-hash"
    rows = [] if first else json.loads(metrics.read_text())
    for pair, side in race.schedule(3, runner):
        if first != (pair == 1):
            continue
        engine = "baseline" if side == "gradle" else "tandoor"
        race.fresh("tandoor")
        race.forget_derived()
        race.settle()
        root = race.APP
        baseline = snapshot([*root.rglob("*baseline*.xml"), *root.rglob("*.lock")])
        done, flags = Event(), set()
        def sample():
            while not done.wait(1):
                for path in Path("/proc").glob("[0-9]*/cmdline"):
                    try:
                        cmd = path.read_bytes().split(b"\0")
                    except OSError:
                        continue
                    if not cmd[0].endswith(b"/java"):
                        continue
                    if b"-Xss8m" in cmd or any(a.endswith(b"/LintJobs.java") for a in cmd):
                        flags.update(a.decode() for a in cmd if a.startswith((b"-XX:FreqInlineSize=",b"-XX:TieredStopAtLevel=")))
        watch = Thread(target=sample,daemon=True)
        watch.start()
        start = time.time()
        try:
            out, stats = race.build("tandoor", True, engine=engine)
        finally:
            done.set()
            watch.join(timeout=5)
        race.stop_all()
        made = race.keep("tandoor", out)
        report = json.loads(out)
        assert report["reused"] == 0 and report["ok"]
        assert baseline == snapshot(baseline)
        folder = root / ".tandoor/debug"
        jobs = list(folder.rglob("lint/arguments.code"))
        assert len(jobs) == len(report["reports"])
        files = snapshot([*(root / f for r in report["reports"] for f in r["files"]), *jobs,
                          *(p.with_suffix(".text") for p in jobs), *folder.rglob("*.class"), *folder.rglob("*baseline*.xml")])
        assert any(p.suffix == ".class" for p in files)
        digest = sha256(out)
        for file, value in sorted((files | baseline).items()):
            digest.update(os.fsencode(file) + b"\0" + value)
        if not rows:
            proof.write_bytes(digest.digest())
        assert digest.digest() == proof.read_bytes(), "output differs"
        elapsed = round((folder / "LintJobs.java").stat().st_mtime - start, 2)
        row = dict(app=app, runner=runner, pair=pair, engine=engine, compile=elapsed, jit=sorted(flags),
                   files=len(files), reports=len(jobs), **stats, findings=made["findings"])
        rows.append(row)
        print(json.dumps(row), flush=True)
        metrics.write_text(json.dumps(rows))
    if first and app == "homesafe" and runner == 0:
        print("Screen passed" if rows[1]["seconds"] < rows[0]["seconds"] else "First pair lost", flush=True)


if __name__ == "__main__":
    try:
        run()
    except Exception as e:
        frame = e.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        sys.exit(f"{type(e).__name__} at {Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno}")
