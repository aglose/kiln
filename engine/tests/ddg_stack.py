"""Hosted DuckDuckGo stack experiment. Share the local race's app-only prefix."""
from collections import Counter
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


def diagnostics(label, warm, clean):
    # Exact records including complete message text, location, fix and multiplicity.
    before, after = Counter(warm), Counter(clean)
    removed, added = before - after, after - before
    print(label, len(warm), len(clean), "only warm", removed.total(), "only clean", added.total())
    if not warm or not clean:
        raise ValueError("no app Kotlin warnings")
    # This experiment is restricted to the pinned public DDG checkout. Keep
    # full differing diagnostics in the job output, out of timing artifacts.
    for side, delta in (("warm", removed), ("clean", added)):
        for record, count in delta.items():
            print(label, side, count, record)
    return not removed and not added


def main():
    if (os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or os.environ["APP"] != "duckduckgo"
            or os.environ["APP_ONLY"] != "true"):
        raise RuntimeError("hosted DuckDuckGo app_only only")
    temp = Path(os.environ["RUNNER_TEMP"])
    arms = race.prepare_projects("duckduckgo", temp)
    main = arms["main"]
    candidate = arms["candidate"]
    # Keep both trials on precisely the same checkout with independent
    # processes, stores and outputs. Reset the fixture before each prime.
    arms["original"] = race.Arm("original", candidate.edits, temp)
    rows, failures = {}, []
    reference = None
    for tool in ("main", "original", "candidate"):
        arm = arms[tool]
        arm.edits.change("app-signature", 0)
        arm.edits.change("app-body", 0)
        arm.warm()
        rows[tool] = session(arm, 1)
        if tool != "main":
            for case, digest in main.hashes.items():
                if case != "clean" and digest != arm.hashes[case]:
                    failures.append((tool, case, "APK vs baseline"))
            profile = rows[tool]["app-signature"]["app"]
            if profile["kotlin"]["mode"] != "isolated" or profile["ksp"]["seconds"] <= 0:
                failures.append((tool, "missing isolated Kotlin or KSP"))
        clean = temp / f"check-{tool}"
        arm.build("clean", 1, clean=True, clean_dir=clean)
        if arm.hashes["clean"] != arm.hashes["app-signature"]:
            failures.append((tool, "APK vs own clean"))
        print(tool, "clean signed APK equal", arm.hashes["clean"] == arm.hashes["app-signature"])
        d = arm.diagnostics
        if tool == "main":
            # Original main did not replay unaffected source diagnostics.
            # Its uncached full compile is the reference for both trials.
            reference = d["clean"]
        else:
            for case in ("warm", "app-body", "app-signature"):
                if not diagnostics(tool + " " + case + " vs prime", d[case], d["prime"]):
                    failures.append((tool, case, "prime diagnostics"))
            if not diagnostics(tool + " vs own clean", d["app-signature"], d["clean"]):
                failures.append((tool, "own clean diagnostics"))
            if not diagnostics(tool + " vs baseline clean", d["app-signature"], reference):
                failures.append((tool, "baseline clean diagnostics"))
            if not diagnostics(tool + " clean vs baseline clean", d["clean"], reference):
                failures.append((tool, "clean control diagnostics"))
        # Clean APK established above. Match the initial test before
        # comparing every row. Report both checks even on a warning mismatch.
        arm.build("test", 0, clean=True, clean_dir=clean)
        expected = lookup_rows(clean, arm.root)
        if not any("@test/" in key for key, _ in expected):
            raise ValueError("missing clean test lookup rows")
        if tool == "main":
            baseline = expected
        try:
            compare(lookup_rows(Path(arm.env["TANDOOR_OUT"]), arm.root), expected)
            if tool != "main":
                compare(expected, baseline)
        except ValueError as error:
            failures.append((tool, str(error)))
        shutil.rmtree(clean)
        Path("metrics.json").write_text(json.dumps(dict(samples=rows, failures=failures), indent=2) + "\n")
    if failures:
        raise ValueError(failures)


if __name__ == "__main__":
    main()
