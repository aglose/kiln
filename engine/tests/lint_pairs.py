"""Three full Gradle, base and candidate lint builds on the same hosted runner, reversing order."""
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
    assert case == "lint" and os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
    race.prepare()
    for tool in race.TOOLS:
        race.fresh(tool)
        race.build(tool, False)
        race.stop_all()
    proof, rows = None, []
    for pair in range(1, 4):
        engines = ["gradle", "baseline", "tandoor"]
        if (pair + runner) % 2 == 0:
            engines.reverse()
        for engine in engines:
            tool = "gradle" if engine == "gradle" else "tandoor"
            race.fresh(tool)
            race.forget_derived()
            root = race.APP
            baseline = snapshot([*root.rglob("*baseline*.xml"), *root.rglob("*.lock")])
            race.settle()
            if tool == "gradle":
                out, stats = race.build(tool, True)
                race.stop_all()
                made = race.keep(tool, out)
                row = dict(runner=runner, pair=pair, engine=engine, **stats, findings=made["findings"])
                print(json.dumps(row), flush=True)
                rows.append(row)
                continue
            done, flags, huge = Event(), set(), [0]
            def sample():
                while not done.wait(1):
                    for path in Path("/proc").glob("[0-9]*/cmdline"):
                        try:
                            cmd = path.read_bytes().split(b"\0")
                            if not any(a.endswith(b"/LintJobs.java") for a in cmd):
                                continue
                            flags.update(a.decode() for a in cmd if a.startswith((b"-XX:FreqInlineSize=",b"-XX:+UseTransparentHugePages")))
                            for line in (path.parent / "smaps_rollup").read_text().splitlines():
                                if line.startswith("AnonHugePages:"):
                                    huge[0] = max(huge[0], int(line.split()[1]) // 1024)
                        except OSError:
                            continue
            watch = Thread(target=sample,daemon=True)
            watch.start()
            start = time.time()
            try:
                out, stats = race.build(tool, True, engine=engine)
            finally:
                done.set()
                watch.join(timeout=5)
            race.stop_all()
            made = race.keep(tool, out)
            report = json.loads(out)
            assert report["reused"] == 0 and report["ok"]
            assert baseline == snapshot(baseline)
            folder = root / ".tandoor/debug"
            jobs = list(folder.rglob("lint/arguments.code"))
            assert len(jobs) == len(report["reports"]) == 17
            files = snapshot([*(root / f for r in report["reports"] for f in r["files"]), *jobs,
                              *(p.with_suffix(".text") for p in jobs), *folder.rglob("*.class"), *folder.rglob("*baseline*.xml")])
            assert any(p.suffix == ".class" for p in files)
            digest = sha256(out)
            for file, value in sorted((files | baseline).items()):
                digest.update(os.fsencode(file) + b"\0" + value)
            proof = proof or digest.digest()
            assert digest.digest() == proof, "output differs"
            elapsed = round((folder / "LintJobs.java").stat().st_mtime - start, 2)
            row = dict(runner=runner, pair=pair, engine=engine, compile=elapsed, jit=sorted(flags), huge_mib=huge[0],
                       files=len(files), reports=len(jobs), **stats, findings=made["findings"])
            print(json.dumps(row), flush=True)
            assert "-XX:FreqInlineSize=70" in flags
            assert ("-XX:+UseTransparentHugePages" in flags) == (engine == "tandoor")
            rows.append(row)
        assert not race.check(race.environment("tandoor"))
        print("Matched all files and Gradle findings", pair)
        Path("metrics.json").write_text(json.dumps(rows))


if __name__ == "__main__":
    try:
        run()
    except Exception as e:
        frame = e.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        sys.exit(f"{type(e).__name__} {e if isinstance(e,race.Failed) else ''} at {Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno}")
