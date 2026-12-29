"""Recognize the wiring fixture's Gradle Maven Central throttle, never a mixed failure."""
import re


FAILURE = "FAILURE: Build failed with an exception."
HEADER = ["* What went wrong:", "A problem occurred configuring root project 'wiring'.",
          "> Could not resolve all artifacts for configuration 'classpath'."]
CENTRAL = r"https://repo\.maven\.apache\.org/maven2/[a-zA-Z0-9_./+%-]+"
COORDINATE = r"[\w.+-]+:[\w.+-]+:[\w.+-]+"
THROTTLED = "> Received status code 429 from server: Too Many Requests"


def rate_limited(stderr: str) -> bool:
    lines = [line.rstrip() for line in stderr.splitlines() if line.strip()]
    if ([line for line in lines if line.startswith("FAILURE:")] != [FAILURE]
            or lines.count(HEADER[0]) != 1 or lines.count("* Try:") != 1
            or sum(line.startswith("BUILD FAILED") for line in lines) != 1
            or not lines[-1].startswith("BUILD FAILED in ")):
        return False
    start = lines.index(FAILURE) + 1
    if lines[start:start + len(HEADER)] != HEADER:
        return False
    end = lines.index("* Try:")
    if any(not line.startswith(("> Run with ", "> Get more help at ")) for line in lines[end + 1:-1]):
        return False
    causes = lines[start + len(HEADER):end]
    if causes and re.fullmatch(r"> There are [1-9]\d* more failures with identical causes\.", causes[-1]):
        causes.pop()

    # Every cause must lead to a matching resource, HTTP method and status.
    # Gradle can collapse sibling failures, or nest the first error under a
    # disabled repository. A dangling resolution error cannot be retried.
    pending = None
    matched = False
    remaining = iter(causes)
    for raw in remaining:
        line = raw.lstrip()
        depth = len(raw) - len(line)
        if line == "Required by:" or re.fullmatch(
                rf"buildscript of root project 'wiring'(?: > {COORDINATE})+", line):
            if pending is None:
                return False
            continue
        if pending is not None and depth <= pending:
            return False
        if (re.fullmatch(rf"> Could not resolve {COORDINATE}\.", line)
                or line == "> Repository MavenRepo is disabled due to earlier error below:"):
            pending = depth
            continue
        resource = re.fullmatch(rf"> Could not get resource '({CENTRAL})'\.", line)
        if pending is None or not resource:
            return False
        method, status = next(remaining, ""), next(remaining, "")
        if (method.strip() not in {f"> Could not {verb} '{resource[1]}'." for verb in ("GET", "HEAD")}
                or status.strip() != THROTTLED):
            return False
        pending = None
        matched = True
    return matched and pending is None
