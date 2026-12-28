#!/usr/bin/env python3
"""Run KotlinConf shared JVM tests against a pinned prebuilt Gradle test report."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from xml.etree import ElementTree

from kmp import TANDOOR, tandoor
from kotlinconf_shared import MODULE, prepare


def cases(folder):
    names = []
    for report in folder.glob("*.xml"):
        for case in ElementTree.parse(report).iter("testcase"):
            if any(case.find(tag) is not None for tag in ("failure", "error", "skipped")):
                raise AssertionError(f"Unexpected test outcome in {report}")
            names.append((case.attrib["classname"], case.attrib["name"].removesuffix("[jvm]")))
    assert len(names) == len(set(names)) == 10, names
    return sorted(names)


def check(source, work):
    expected = cases(source / MODULE / "build/test-results/jvmTest")
    _, root = prepare(source, work, android=False)
    subprocess.run([TANDOOR, "lock"], cwd=root, check=True)
    command = ["test", ":app:shared", "--target", "jvm", "--locked"]
    try:
        result = tandoor(root, *command)
        assert result["passed"] == 10 and result["failed"] == 0, result
        assert cases(Path(result["modules"][0]["xml"])) == expected
        assert tandoor(root, *command, "--offline")["modules"][0]["same"]
        print("Matched all ten KotlinConf JVM tests and reused the offline result.")
    finally:
        subprocess.run([TANDOOR, "stop"], cwd=root)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    args = parser.parse_args()
    os.environ["TANDOOR_CACHE"] = "off"
    os.environ.pop("TANDOOR_OUT", None)
    with TemporaryDirectory() as tmp:
        check(args.source.resolve(), Path(tmp).resolve())
