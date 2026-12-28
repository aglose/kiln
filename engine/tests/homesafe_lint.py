"""Compare full Android lint reports privately before delegating any checks to Greenlight."""
from collections import Counter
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


def check_lint(reference, project, env, run, tandoor, Blocked):
    baseline = Path("androidApp/lint-baseline.xml")
    original = (reference / baseline).read_bytes()
    run(reference, env, ["./gradlew", "--no-daemon", "--no-scan", "--no-build-cache",
                         ":androidApp:lintDebug"], "Gradle lint")
    report = tandoor(project, env, "lint", "debug", ":androidApp", "--once", "--locked")
    if any((root / baseline).read_bytes() != original for root in (reference, project)):
        raise Blocked("lint: baseline changed")
    try:
        paths = []
        for row in report["reports"]:
            if row["ok"] is not True:
                raise ValueError("Failed module")
            path, = [Path(f) for f in row["files"] if f.endswith(".xml")]
            path = (project / path).resolve(strict=True)
            if not path.is_relative_to((project / ".tandoor/debug").resolve()) or path in paths:
                raise ValueError("Unexpected lint XML")
            paths.append(path)
        expected = findings(reference, [reference / "androidApp/build/reports/lint-results-debug.xml"])
        actual = findings(project, paths)
    except (OSError, KeyError, TypeError, AttributeError, ValueError, ElementTree.ParseError):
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
