"""Hosted DuckDuckGo stack experiment. Share the local race's app-only prefix."""
from contextlib import redirect_stdout
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct

import local_race as race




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
    rows = arm.session(revision, app_only=True)
    return {"warm": arm.warm_row, **rows}


def verify(main, candidate, rows, clean, revision):
    for case, digest in main.hashes.items():
        if candidate.hashes[case] != digest:
            raise ValueError("candidate differs from main at " + case)
    profile = rows["candidate"]["app-signature"]["app"]
    if profile["kotlin"]["mode"] != "isolated" or profile["ksp"]["seconds"] <= 0:
        raise ValueError("expected isolated Kotlin compilation and real KSP")
    main.build("clean", revision, clean=True, same="app-signature")
    if candidate.diagnostics["app-signature"] != main.diagnostics["clean"]:
        raise ValueError("app Kotlin warnings differ from clean")
    # Prime also included a filtered test. Do the same for clean after checking
    # the APK. Compare all lookup rows including those from the test module.
    main.build("test", 0, clean=True, clean_dir=clean)
    expected = lookup_rows(clean, main.root)
    if not any("@test/" in key for key, _ in expected):
        raise ValueError("missing clean test lookup rows")
    compare(lookup_rows(Path(candidate.env["TANDOOR_OUT"]), candidate.root), expected)
    shutil.rmtree(clean)


def main():
    if (os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or os.environ["APP"] != "duckduckgo"
            or os.environ["APP_ONLY"] != "true"):
        raise RuntimeError("hosted DuckDuckGo app_only only")
    temp = Path(os.environ["RUNNER_TEMP"])
    arms = race.prepare_projects("duckduckgo", temp)
    runner = int(os.environ["RUNNER_INDEX"])
    for tool in race.TOOLS:
        arms[tool].warm()
    trials = race.tune(arms["gradle"])
    samples = []
    for r in range(1, 6):
        rows = {tool: session(arms[tool], r) for tool in race.order(r-1, runner)}
        verify(arms["main"], arms["candidate"], rows, temp / f"clean-{r}", r)
        samples.append(rows)
        result = dict(app="duckduckgo", runner=runner, app_only=True, samples=samples,
                      main=os.environ["MAIN_SHA"], candidate=os.environ["CANDIDATE_SHA"],
                      tuning=trials, setting=arms["gradle"].setting)
        Path("metrics.json").write_text(json.dumps(result, indent=2) + "\n")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary, redirect_stdout(summary):
        race.report(samples)


if __name__ == "__main__":
    main()
