"""Check complete clean-build outputs in memory. Emit only fixed categories on mismatch."""
import hashlib
import json
from pathlib import Path


def require(test, category):
    if not test:
        raise ValueError(category)


def sha(path):
    require(path.is_file() and path.stat().st_size > 0, "missing or empty output")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").digest()


def outputs(race, case, raw):
    report = json.loads(raw)
    root = Path(race) / "app"
    work = root / ".tandoor"
    require(report["ok"] and isinstance(report["warnings"], list), "build failed or warnings missing")
    sums = {"warnings": report["warnings"]}

    def files(key, paths, required=True):
        rows = {str(p.relative_to(race)): sha(p) for p in paths}
        require(rows or not required, "missing " + key)
        sums[key] = rows

    compiled = [p for p in work.rglob("*") if p.is_file()]
    files("classes", (p for p in compiled if p.suffix == ".class"))
    files("metadata", (p for p in compiled if p.suffix in (".kotlin_module",".kotlin_builtins")))
    files("dex", (p for p in compiled if p.suffix == ".dex"), case != "lint")
    if case == "lint":
        require(report["reports"] and all(r["ok"] and r["files"] for r in report["reports"]), "lint reports")
        files("lint", (root / name for r in report["reports"] for name in r["files"]))
        sums["lint-console"] = [(r["module"], r["text"]) for r in report["reports"]]
    else:
        artifact = "bundle" if case == "bundle" else "apk"
        binary = root / report[artifact]
        files(artifact, [binary])
        if case in ("optimized", "bundle"):
            files("mapping", [binary.parent / "mapping.txt"])
            files("shrink reports", (p for p in compiled if p.name in
                  {"mapping.txt", "mapping-base.txt", "configuration.txt", "seeds.txt", "usage.txt"}))
        if case == "stability":
            files("stability", (p for p in (race / "stability").rglob("*") if p.is_file()))
    return sums


def compare(reference, actual):
    changed = sorted(k for k in reference.keys() | actual.keys() if reference.get(k) != actual.get(k))
    require(not changed, "different " + ", ".join(changed))
