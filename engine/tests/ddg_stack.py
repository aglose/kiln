"""Hosted DuckDuckGo stack experiment. Share the local race's app-only prefix."""
from contextlib import redirect_stdout
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct

import local_race as race

ENGINES = ("main", "base", "delegates", "candidate")
LIBRARY = ("middle-body", "low-body", "middle-signature", "low-signature")


def lookup_rows(output, root):
    # Compare all hashes and distinguish an empty set from an unknown row.
    # Source names include the checkout or generated-output path.
    result = {}
    for names in output.glob("playDebug/**/names"):
        if not names.is_file():
            continue
        module = names.relative_to(output).as_posix()
        with names.open("rb") as f:
            while size := f.read(2):
                length, = struct.unpack(">H", size)
                path = f.read(length)
                for base, tag in ((output, b"OUT"), (root, b"SRC")):
                    prefix = os.fsencode(base) + b"/"
                    if path.startswith(prefix):
                        path = tag + path[len(prefix)-1:]
                        break
                key = (module, path)
                count, = struct.unpack(">i", f.read(4))
                data = f.read(max(count, 0)*8)
                if key in result or count < -1 or len(data) != max(count, 0)*8:
                    raise ValueError("invalid lookup record")
                result[key] = (count, hashlib.sha256(data).digest())
    for module in ("app", "duckchat-impl", "common-utils"):
        if not any(k.endswith(f"/{module}/names") for k, p in result):
            raise ValueError(f"no {module} lookup rows")
    return result


def compare(warm, clean):
    if warm != clean:
        diff = [k for k in warm.keys() | clean.keys() if warm.get(k) != clean.get(k)]
        print("Lookup differences", len(diff))
        for k in sorted(diff)[:10]:
            print(k[0], k[1].split(b"/")[-1], warm.get(k, [None])[0], clean.get(k, [None])[0])
        raise ValueError("warm lookups differ from clean")
    print("All", len(clean), "lookup rows matched clean")


def session(arm, revision):
    # Preserve app_only's order, restart and warm-up, then continue in the same daemon.
    e = arm.edits
    arm.hashes.clear()
    try:
        arm.build("restart", revision)
        hot = 50 + revision
        e.change("app-body", hot)
        arm.build("warm", revision, marker=f"local_app_{hot}_body")
        arm.build("unchanged", revision, same="warm")
        rows = {}
        for case in (*race.APP_CASES, *LIBRARY):
            e.change("app-body" if case == "undo" else case, hot if case == "undo" else revision)
            marker = f"local_app_{hot}_body" if case in ("undo", "app-signature") else None
            if case.endswith("-body"):
                marker = f"local_{case.split('-')[0]}_{revision}_body"
            rows[case] = arm.build(case, revision, marker=marker, same="warm" if case == "undo" else None)
            if case == "app-signature" and arm.tool in ("candidate", "delegates", "main"):
                arm.app_rows = lookup_rows(Path(arm.env["TANDOOR_OUT"]), arm.root)
                arm.app_inputs = {e.files[k]: e.files[k].read_bytes() for k in ("middle", "low")}
        return rows
    finally:
        arm.stop()


def main():
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or os.environ["APP"] != "duckduckgo":
        raise RuntimeError("hosted DuckDuckGo only")
    temp = Path(os.environ["RUNNER_TEMP"])
    screen = os.getenv("SCREEN") == "true"
    arms = race.prepare_projects("duckduckgo", temp, stack=not screen)
    runner = int(os.environ["RUNNER_INDEX"])
    tools = ("main",) if screen else ("gradle", *ENGINES)
    for tool in tools:
        arms[tool].warm()
        print(tool, "free GiB", shutil.disk_usage(temp).free >> 30)
    trials = {} if screen else race.tune(arms["gradle"])
    samples = []
    for r in range(1, 2 if screen else 6):
        rows = {tool: session(arms[tool], r) for tool in race.order(r-1, runner, tools)}
        main = arms["main"]
        if not screen:
            for tool in ENGINES[1:]:
                for case, digest in main.hashes.items():
                    if arms[tool].hashes[case] != digest:
                        raise ValueError(f"{tool} differs from main at {case}")
        for case in ("app-signature", "low-signature"):
            # Check the app-only edit before any library changes and again
            # after the complete sequence. Never reuse warm outputs.
            before = {f: (f.read_bytes(), f.stat()) for f in main.app_inputs}
            try:
                if case == "app-signature":
                    for f, data in main.app_inputs.items():
                        f.write_bytes(data)
                main.build("clean", r, clean=True, same=case)
                clean = temp / f"clean-{r}"
                # APK equality is established by build above. Prime included
                # the filtered test, so run the identical test against clean
                # outputs before comparing every production and test row.
                main.build("test", 0, clean=True, clean_dir=clean)
                expected = lookup_rows(clean, main.root)
                if not any("@test/" in key for key, _ in expected):
                    raise ValueError("missing clean test lookup rows")
                for tool in (("main",) if screen else ("delegates", "candidate")):
                    arm = arms[tool]
                    actual = arm.app_rows if case == "app-signature" else lookup_rows(Path(arm.env["TANDOOR_OUT"]), arm.root)
                    print(tool, case)
                    compare(actual, expected)
                shutil.rmtree(clean)
            finally:
                if case == "app-signature":
                    for f, (data, stat) in before.items():
                        f.write_bytes(data)
                        os.utime(f, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        samples.append(rows)
        result = dict(app="duckduckgo", runner=runner, screen=screen, app_only=True, samples=samples,
                      revisions={t: os.getenv(t.upper()+"_SHA") for t in ENGINES},
                      tuning=trials, setting=arms["gradle"].setting)
        Path("metrics.json").write_text(json.dumps(result, indent=2) + "\n")
    if not screen:
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary, redirect_stdout(summary):
            race.report(samples)


if __name__ == "__main__":
    main()
