"""Compare full Android lint reports privately before delegating any checks to Greenlight."""
from collections import Counter
import json
from pathlib import Path
import re
from xml.etree import ElementTree


def findings(root, reports):
    result = Counter()
    for report in reports:
        xml = ElementTree.parse(report).getroot()
        if xml.tag != "issues" or xml.get("type") == "baseline":
            raise ValueError("Expected lint results")
        for issue in xml:
            issue_id, severity = issue.attrib["id"], issue.attrib["severity"]
            if issue.tag != "issue" or not issue_id or severity not in ("Warning", "Information", "Hint"):
                raise ValueError("Invalid or failing lint result")
            if issue_id == "LintBaselineFixed":
                # Each isolated run sees only part of the app. The same unused
                # baseline entry can therefore appear in several reports.
                continue
            if issue_id == "LintBaseline":
                counts = re.findall(r"\b([0-9]+) (error|warning|hint)s?\b", issue.attrib["message"].lower())
                if not counts:
                    raise ValueError("Missing baseline counts")
                for count, kind in counts:
                    result[issue_id, severity, kind] += int(count)
                continue
            locations = []
            for location in issue.findall("location"):
                path = Path(location.attrib["file"])
                if not path.is_absolute():
                    path = root / "androidApp" / path
                locations.append((path.resolve().relative_to(root.resolve()), location.get("line"), location.get("column")))
            if not locations:
                raise ValueError("Unlocated lint finding")
            # Multiple calls on one line can produce different diagnostics
            # for the same rule. Keep the text private and normalize only
            # the disposable checkout prefix, never source filenames.
            message = issue.attrib["message"].replace(str(root.resolve()) + "/", "").replace(str(root.absolute()) + "/", "")
            result[issue_id, severity, message, tuple(locations)] += 1
    if not any(key[0] == "LintBaseline" for key in result):
        raise ValueError("Expected the application lint baseline")
    return result


def lint_modules(model):
    # The captured Gradle runtime classpath already contains transitive
    # projects, including dependencies absent from the compile classpath.
    modules = {m["path"]: m for m in model["modules"]}
    app = modules[":androidApp"]
    if (len(modules) != len(model["modules"]) or model["variant"] != "debug"
            or app["kind"] != "androidApplication" or app["variant"] != "debug"
            or app["android"]["lint"]["dependencies"] is not True
            or not isinstance(app["runtime"], list)):
        raise ValueError("Expected a full debug dependency model")
    expected = {":androidApp"}
    for entry in app["runtime"]:
        if "unresolved" in entry or ("module" in entry) == ("lib" in entry):
            raise ValueError("Invalid runtime dependency")
        if "module" in entry:
            name = entry["module"]
            if (not re.fullmatch(r"(?::[\w-]+)+", name)
                    or name not in modules or name in expected):
                raise ValueError("Invalid runtime module")
            expected.add(name)
    if len(expected) == 1:
        raise ValueError("Missing application dependencies")
    return expected


def lint_paths(project, report, expected):
    if report["ok"] is not True or report["vital"] is not False:
        raise ValueError("Expected full debug lint")
    pending = expected.copy()
    paths = []
    for row in report["reports"]:
        name = row["module"]
        if row["ok"] is not True or name not in pending:
            raise ValueError("Unexpected or failed module")
        pending.remove(name)
        path, = [Path(f) for f in row["files"] if f.endswith(".xml")]
        path = project.resolve() / path
        owner = project.resolve() / ".tandoor/debug" / name[1:].replace(":", "/")
        if path != owner / "lint/results.xml" or path.resolve(strict=True) != path or not path.is_file():
            raise ValueError("Unexpected lint XML")
        paths.append(path)
    if pending:
        raise ValueError("Missing lint module")
    return paths


def check_lint(reference, project, env, run, tandoor, Blocked):
    baseline = Path("androidApp/lint-baseline.xml")
    original = (reference / baseline).read_bytes()
    try:
        modules = lint_modules(json.loads((project / ".tandoor/gradle.json").read_bytes()))
    except (OSError, KeyError, TypeError, ValueError):
        raise Blocked("lint: incomplete Gradle model") from None
    run(reference, env, ["./gradlew", "--no-daemon", "--no-scan", "--no-build-cache",
                         ":androidApp:lintDebug"], "Gradle lint")
    report = tandoor(project, env, "lint", "debug", ":androidApp", "--once", "--locked")
    if any((root / baseline).read_bytes() != original for root in (reference, project)):
        raise Blocked("lint: baseline changed")
    try:
        paths = lint_paths(project, report, modules)
        expected = findings(reference, [reference / "androidApp/build/reports/lint-results-debug.xml"])
        actual = findings(project, paths)
    except (OSError, KeyError, TypeError, AttributeError, ValueError, RuntimeError, ElementTree.ParseError):
        raise Blocked("lint: missing, invalid or failing XML evidence") from None
    if expected != actual:
        def summary(delta):
            # Explain baseline drift separately from live findings without
            # exposing paths, custom rule names or diagnostic text in CI.
            counts = [sum(n for key, n in delta.items() if key[0] == "LintBaseline" and key[2] == kind)
                      for kind in ("error", "warning", "hint")]
            total = sum(delta.values())
            return (f"{total} (active={total-sum(counts)} baseline_errors={counts[0]} "
                    f"baseline_warnings={counts[1]} baseline_hints={counts[2]})")
        raise Blocked(f"lint: only_gradle={summary(expected-actual)} only_tandoor={summary(actual-expected)}")
