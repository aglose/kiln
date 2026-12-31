"""Compare two instrumented Tandoor binaries on the same DuckDuckGo checkout."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile

from duckduckgo_profile import (EDITS, REVISION, VARIANT, check_ksp_reuse, edited,
                                measure, prepare, server, sha256)
from local_edits import Edits, LEVELS

BODIES = ("app", "duckchat-impl", "warning", "alias", "wildcard")
MODULES = {"app": "app", "middle": "duckchat-impl", "low": "common-utils"}


def read_fanout(report):
    result = {}
    for steps in report["modules"].values():
        for step in steps:
            if not step["ran"] or "fanout" not in step:
                continue
            stats = dict(step["fanout"])
            prediction = step.get("lookup_prediction", {})
            if "directReaders" in prediction:
                stats["directReaders"] = len(prediction["directReaders"])
                stats["unknownReaders"] = len(prediction["unknown"])
            result[step["step"]] = stats
    return result


def sample(root, session, label, offline=True):
    # All checks below run outside the measured CLI interval. Reuse the exact
    # output path across fresh servers so lookup records compare byte for byte.
    row = measure(root, session, label, offline=offline)
    out = Path(session[1]["TANDOOR_OUT"])
    report = json.loads((out / "why.json").read_text())
    row["fanout"] = read_fanout(report)
    row["lookups"] = {module: sha256(out / VARIANT / module / "names") for module in EDITS}
    for step, counts in row["fanout"].items():
        if label != "initial":
            print(label, step, counts, flush=True)
    # The APK hash is sufficient for comparisons between arms. Do not
    # retain a complete ZIP directory for every build on the runner.
    return {k: v for k, v in row.items() if not k.startswith("_")}


def equal(left, right):
    for key in ("sha256", "lookups"):
        if left[key] != right[key]:
            raise AssertionError(f"{left['label']} vs {right['label']}: different {key}")


@contextmanager
def engine(binary, root, out):
    # Own both the client and the server. Stop before removing this arm's outputs.
    path = os.environ["PATH"]
    try:
        os.environ["PATH"] = str(binary.parent) + os.pathsep + path
        if Path(shutil.which("tandoor")).resolve() != binary.resolve():
            raise RuntimeError("wrong tandoor executable on PATH")
        if out.exists():
            raise RuntimeError("expected fresh benchmark output")
        with server(root, out) as session:
            yield session
    finally:
        os.environ["PATH"] = path


def run_arm(root, out, binary, edits):
    for level in LEVELS:
        edits.change(level + "-signature", 0)
    with engine(binary, root, out) as session:
        first = sample(root, session, "initial", offline=False)
        noop = sample(root, session, "unchanged")
        equal(first, noop)
        if noop["ran"]:
            raise AssertionError("unchanged build performed work")
        rows = [first, noop]
        for case in BODIES:
            with edited(root, case) as required:
                row = sample(root, session, "edit " + case)
                if not required.issubset(row["compilers"]):
                    raise AssertionError(f"{case} skipped the requested compiler")
                if case not in ("alias", "wildcard") and row["sha256"] == first["sha256"]:
                    raise AssertionError(f"{case} left the APK unchanged")
            undo = sample(root, session, "undo " + case)
            equal(first, undo)
            rows.extend((row, undo))
        check_ksp_reuse(rows)
        # Existing local-race sources have call sites crossing both module
        # boundaries. Accumulate changes so the last clean build checks all three.
        for level, module in MODULES.items():
            case = level + "-signature"
            edits.change(case, 1)
            row = sample(root, session, case)
            if f":{module} kotlin" not in row["compilers"] or row["sha256"] == rows[-1]["sha256"]:
                raise AssertionError(f"{case} did not change the compiled app")
            rows.append(row)
    shutil.rmtree(out)
    return rows


def compare(arms):
    a, b = arms["baseline"], arms["candidate"]
    if not a or [r["label"] for r in a] != [r["label"] for r in b]:
        raise AssertionError("different build sequences")
    for before, after in zip(a, b):
        equal(before, after)
    for name, rows in arms.items():
        if not any("compiled" in f for row in rows[2:] for f in row["fanout"].values()):
            raise AssertionError(f"{name} has no measured incremental compilations")


def summary(arms, output):
    print("### DuckDuckGo Kotlin fanout\n", file=output)
    print("Each cell shows baseline → candidate. File counts sum distinct Kotlin sources per "
          "invocation across modules. A dash means the compiler did not report complete counts.\n", file=output)
    print("| Build | Wall s | Requested files | Compiled files | IC rounds |", file=output)
    print("|---|---:|---:|---:|---:|", file=output)
    def total(row, field):
        reports = row["fanout"].values()
        if not reports or any(field not in f or f["mode"] not in ("incremental", "isolated") for f in reports):
            return "–"
        return str(sum(len(f[field]) if field == "rounds" else f[field] for f in reports))
    for a, b in zip(arms["baseline"][2:], arms["candidate"][2:]):
        cells = [a["label"], f"{a['seconds']:.2f} → {b['seconds']:.2f}"]
        for field in ("requested", "compiled", "rounds"):
            cells.append(f"{total(a, field)} → {total(b, field)}")
        print("| " + " | ".join(cells) + " |", file=output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--reverse", action="store_true")
    args = parser.parse_args()
    binaries = {"baseline": args.baseline.resolve(), "candidate": Path(shutil.which("tandoor")).resolve()}
    if args.reverse:
        binaries = dict(reversed(binaries.items()))
    os.environ.update(TANDOOR_KOTLIN_FANOUT="1", TANDOOR_LOOKUP_SHADOW="1", TANDOOR_CACHE="off")
    with tempfile.TemporaryDirectory() as temp:
        root, out = Path(temp).resolve() / "project", Path(temp).resolve() / "outputs"
        os.environ["TANDOOR_OUT"] = str(root / ".tandoor")
        prepare(args.source.resolve(), root, VARIANT)
        lock = (root / "tandoor.lock").read_bytes()
        edits = Edits(root, "duckduckgo")
        arms = {}
        for name, binary in binaries.items():
            print("Profiling", name, sha256(binary), flush=True)
            arms[name] = run_arm(root, out, binary, edits)
        compare(arms)
        with engine(binaries["candidate"], root, out) as session:
            clean = sample(root, session, "clean signatures")
        equal(arms["candidate"][-1], clean)
        if lock != (root / "tandoor.lock").read_bytes():
            raise AssertionError("lock changed")
        report = dict(revision=REVISION, order=list(arms), arms=arms, clean=clean,
                      binaries={name: sha256(binary) for name, binary in binaries.items()})
        args.report.write_text(json.dumps(report, indent=2) + "\n")
        summary(arms, sys.stdout)
        if path := os.getenv("GITHUB_STEP_SUMMARY"):
            with open(path, "a") as output:
                summary(arms, output)
        print("All paired APKs and three modules' lookups matched, including clean signatures.")


if __name__ == "__main__":
    main()
