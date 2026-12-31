"""Compare three clean KotlinConf reports with Gradle on a hosted runner. Aggregate output only."""
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import sys
import xml.etree.ElementTree as ET

import clean_race as race


def snapshot(paths):
    return {str(p.relative_to(race.APP)): sha256(p.read_bytes()).digest() for p in paths if p.is_file()}


def main():
    assert race.config()[:2] == ("kotlinconf", "lint")
    race.prepare()
    for tool in race.TOOLS:
        race.fresh(tool)
        race.build(tool, False)
        race.stop_all()
    gradle, _ = race.clean("gradle")
    race.stop_all()
    g = race.lint_findings(race.KOTLINCONF, "gradle", {})
    print("Gradle", race.keep("gradle", gradle), Counter(k[0] for k in g.elements()))
    assert sum(g.values()) == 3 and any(k[0] == "NotShrinkingResources" and
        any(dict(loc)["file"].endswith("build.gradle.kts") for loc in k[3]) for k in g)
    base, candidate = None, None
    for engine in ["baseline", "tandoor", "tandoor"]:
        root = race.APP
        race.fresh("tandoor")
        before = snapshot([*root.rglob("*.lock"), *root.rglob("*baseline*.xml")])
        race.forget_derived()
        race.settle()
        out, _ = race.build("tandoor", True, engine=engine)
        race.stop_all()
        report = json.loads(out)
        assert report["ok"] and report["reused"] == 0 and len(report["reports"]) == 1
        assert before == snapshot(map(root.joinpath, before))
        found = race.lint_findings(race.KOTLINCONF, "tandoor", report)
        print(engine, race.keep("tandoor", out), "matches", sum((found & g).values()), race.check(race.environment("tandoor")))
        folder = root / ".tandoor/debug"
        job = folder / "app/androidApp/lint"
        files = snapshot([*folder.rglob("*.class"), *folder.rglob("AndroidManifest.xml"),
                          *folder.rglob("*baseline*.xml"), *folder.rglob("generated-res/**/*.xml"), job / "arguments.code"])
        assert len(files) > 1000
        descriptor = ET.parse(job / "project.xml")
        keeps = [Path(e.get("file")) for e in descriptor.findall("module/resource") if e.get("file","").endswith("/firebase_common_keep.xml")]
        print("class/manifest/generated/status files",len(files), "keep files",len(keeps))
        proof = (out, files, snapshot(job.glob("*")))
        if engine == "baseline":
            extras = list((found - g).elements())
            assert len(extras) == 1 and extras[0][0] == "UnusedResources"
            print("extra is generated project_id", "R.string.project_id" in extras[0][2] and
                  any("generated-res/google-services/" in dict(x)["file"] for x in extras[0][3]))
            assert "R.string.project_id" in extras[0][2] and not keeps
            base = (found, files, report["warnings"])
        else:
            original, classes, warnings = base
            assert files == classes and warnings == report["warnings"]
            assert len(keeps) == 1 and "@string/project_id" in keeps[0].read_text()
            assert found == (original & g) and sum(found.values()) == 2
            assert [k[0] for k in (g - found).elements()] == ["NotShrinkingResources"]
            if candidate is not None:
                assert proof == candidate
                print("Two clean reports, warnings, classes and JSON identical")
            candidate = proof


if __name__ == "__main__":
    try:
        main()
    except BaseException as exc:
        frame = exc.__traceback__
        while frame.tb_next:
            frame = frame.tb_next
        sys.exit(f"{type(exc).__name__} at {Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno}")
