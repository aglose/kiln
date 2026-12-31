"""Compare the pinned HomeSafe analyzer's findings outside the build timer."""
from pathlib import Path
import sys
from hashlib import sha256
import json


def prepare(source, tree, temp, lock):
    # Use the upstream overlay and artifact checks on the disposable model.
    sys.path.insert(0, str(source))
    from scripts.ci import tandoor_stability_native as native
    jars = temp / "analyzer-jars"
    jars.mkdir()
    before = (tree / "tandoor.lock").read_text()
    reports = temp / "stability"
    native.overlay(tree, reports, native.artifact(jars, "compose-stability-compiler"))
    declare_outputs(tree, reports, native.gate.MODULES)
    lock(tree)
    native.verify_lock(before, (tree / "tandoor.lock").read_text())
    return native


def declare_outputs(tree, reports, modules):
    # Model each report as a compiler output so that cache restores and the
    # clean control write their own copies, never a shared absolute directory.
    for module in modules:
        model = tree / module / "tandoor.xdl"
        text = model.read_text()
        option = f', "stabilityOutputDir={reports / module}"'
        end = '"strongSkipping=true"] }]'
        if text.count(option) != 1 or text.count(end) != 1:
            raise ValueError("unexpected HomeSafe stability overlay")
        model.write_text(text.replace(option, "").replace(end, '"strongSkipping=true"], outputs ["stabilityOutputDir"] }]'))


def findings(native, root, out, variant="debug"):
    result = {}
    for module in native.gate.MODULES:
        if out is None:
            folder = root / module / "build/stability/compileAndroidMain"
        else:
            folder = Path(out) / variant / Path(module).name / "plugins" / native.PLUGIN / "stabilityOutputDir"
        rows = sorted(native.gate.report((folder / "stability-info.json").read_text(encoding="utf-8")))
        # Retain only a digest between edits, never the project's findings.
        result[module] = sha256(json.dumps(rows).encode()).digest()
    return result


def compare(arms, final):
    expected = arms["gradle"].reports
    if final not in expected:
        raise ValueError("missing Gradle stability control")
    for name, arm in arms.items():
        for case in expected.keys() | arm.reports.keys():
            if arm.reports.get(case) != expected.get(case):
                print(f"Stability comparison failed for {name} after {case}", flush=True)
                raise ValueError(f"stability findings differ for {name}")
