"""Whether lint results that one hosted runner saved are found again on another, and how much time that saves.

    python3 -Bu tests/lint_reuse.py save TANDOOR PROJECT PASSED     lints from nothing and moves its results to PASSED
    python3 -Bu tests/lint_reuse.py restore TANDOOR PROJECT PASSED  starts from them, unchanged and with two edits

Both do what a gate of an app does: host tests first, which fetch and compile everything, then lint. After each reuse lint
runs again without any cache, and every report must have the same bytes. Prints times and counts, nothing of the project.
"""
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from time import monotonic

from homesafe_bench import EDITS, edit_for_lint, lint_files, lint_notes

TEST = ["test", "--variant", "debug", "--locked", "--again", "--once", "--json"]
LINT = ["lint", ":androidApp", "--variant", "debug", "--once", "--locked", "--offline", "--json"]


def main():
    mode, tandoor, root, passed = sys.argv[1], *(Path(a).resolve() for a in sys.argv[2:])
    actions = Path(os.environ["TANDOOR_STORE"]) / "actions"
    rows = []

    def fetched():
        """Gets what only lint needs. A library is all that a failure may name."""
        r = subprocess.run([tandoor, *LINT], cwd=root, env={**os.environ, "TANDOOR_CACHE": "off"}, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if r.returncode:
            missing = re.findall(rb"([\w.:@#-]+): (\S+) is not on this machine", r.stdout)
            if not missing:
                sys.exit("lint failed")
            print("not there with --offline:", *(b" ".join(m).decode() for m in missing), flush=True)
            online = [x for x in LINT if x != "--offline"]
            run("lint that may fetch", online, cache="off")
        # Nothing of this shall help the runs that count, nor what lint heard from the network.
        shutil.rmtree(Path.home() / ".android/cache", ignore_errors=True)
        for d in root.glob(".tandoor/debug/*/lint"):
            shutil.rmtree(d)

    def run(name, command, cache="on"):
        start = monotonic()
        r = subprocess.run([tandoor, *command], cwd=root, env={**os.environ, "TANDOOR_CACHE": cache}, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        seconds = round(monotonic() - start, 1)
        if r.returncode:
            sys.exit(f"{name} failed")
        row = dict(name=name, seconds=seconds)
        if command is LINT:
            row.update(reused=json.loads(r.stdout)["reused"], notes=lint_notes(r.stdout))
        print(json.dumps(row), flush=True)
        rows.append(row)
        return r.stdout

    def inputs():
        """One hash for each report's list of inputs: where two runners differ, their logs show in which reports."""
        return {p.parts[-3]: sha256(p.read_bytes()).hexdigest()[:12] for p in sorted(root.glob(".tandoor/debug/*/lint/inputs"))}

    def clean(name, expected):
        """Only lint starts from nothing: what it reads was compiled by the same steps."""
        for d in root.glob(".tandoor/debug/*/lint"):
            shutil.rmtree(d)
        if lint_files(root, run(name, LINT, cache="off")) != expected:
            sys.exit(f"{name}: the reports differ")

    if mode == "save":
        run("host tests", TEST)
        fetched()
        reports = lint_files(root, run("lint", LINT))
        clean("lint, no cache", reports)
        kept = {p.name for p in (actions / "ac").glob("??/*") if p.read_bytes().split(b"\n", 2)[1].startswith(b"lint ")}
        files = [p for p in actions.rglob("*") if p.is_file()]
        print(len(kept), "lint results among", len(files), "files,", sum(p.stat().st_size for p in files) // 10**6, "MB")
        shutil.move(actions, passed)
    else:
        run("host tests", TEST)
        fetched()
        reports = lint_files(root, run("lint from nothing", LINT))
        print("inputs", json.dumps(inputs()))
        # Another job would have none of this. Its downloads come from a cache of their own.
        shutil.rmtree(root / ".tandoor")
        shutil.rmtree(actions)
        shutil.move(passed, actions)
        run("host tests, restored", TEST)
        if lint_files(root, run("lint, restored", LINT)) != reports:
            sys.exit("the restored reports differ")
        clean("lint, no cache", reports)
        for phase in EDITS:
            edit_for_lint(root, phase)
            # The edit alone, on top of what the other job saved.
            edited = lint_files(root, run(f"lint after an edit ({phase})", LINT))
            clean(f"lint after an edit ({phase}), no cache", edited)
    print("inputs", json.dumps(inputs()))
    Path("metrics.json").write_text(json.dumps(dict(mode=mode, image=os.environ.get("ImageVersion"), rows=rows), indent=1) + "\n")


if __name__ == "__main__":
    main()
