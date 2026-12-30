"""Run with tandoor and Axiomatic 0.17.0 on PATH, using JDK 21."""
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET


def export(name, *extra, success=True):
    dest = root / name
    before = dest.read_bytes() if dest.exists() else None
    result = subprocess.run(["tandoor", "test", ":core", "--once", "--json",
                             "--export-axiom", name, *extra], cwd=root, text=True,
                            capture_output=True, timeout=180)
    assert (result.returncode == 0) == success, (result.stdout, result.stderr)
    if success:
        assert stat.S_IMODE(dest.stat().st_mode) == 0o600
        report = json.loads(result.stdout)
        assert report["passed"] == 2 and report["ok"], report
        return report["modules"][0]["same"]
    assert (dest.read_bytes() if dest.exists() else None) == before
    return result


def prepare(name, *extra, success=True):
    dest = root / name
    result = subprocess.run(["tandoor", "prepare-axiom", ":core", "--once", "--json",
                             "--output", name, *extra], cwd=root, text=True,
                            capture_output=True, timeout=180)
    assert (result.returncode == 0) == success, (result.stdout, result.stderr)
    report = json.loads(result.stdout)
    assert report["ok"] is success and report["testsRun"] is False, report
    assert report["modulesPrepared"] == ([":core@test"] if success else []), report
    if success:
        assert stat.S_IMODE(dest.stat().st_mode) == 0o600
        return dest
    assert report["errors"] and not dest.exists(), report


def run_first(manifest, expected):
    requests = manifest.stem + "-requests.tsv"
    executed = manifest.stem + "-executed"
    # Ask for just one method and check both the request outcome and actual execution.
    # Axiom can report the requested ID even when falling back to a whole class.
    ran.write_text("")
    requested = "example.ExampleTest#first"
    subprocess.run(["axiom", "run", "--manifest", str(manifest), "--tests", requested,
                    "--threads", "1", "--worker-heap", "256m", "--heavy-heap", "256m",
                    "--strict-reconcile",
                    "--reconcile-out", requests, "--junit-xml", executed],
                   cwd=root, check=True, timeout=60,
                   env=dict(os.environ, JAVA_TOOL_OPTIONS="-XX:ActiveProcessorCount=2 -Xmx256m"))
    assert ran.read_text() == expected
    outcome, = (root / requests).read_text().splitlines()[1:]
    assert outcome.split("\t")[:2] == [requested, "passed"], outcome
    cases = [(case.attrib["classname"], case.attrib["name"])
             for xml in (root / executed).rglob("*.xml")
             for case in ET.parse(xml).iter("testcase")]
    assert cases == [("example.ExampleTest", "first")], cases


def classes():
    out = root / ".tandoor"
    files = {p.relative_to(out): p.read_bytes() for p in out.rglob("*.class")}
    assert any(p.name == "ExampleTest.class" for p in files)
    return files


with TemporaryDirectory() as directory:
    root = Path(directory).resolve()
    (root / "tandoor.xdl").write_text('project { name "sample" tools { kotlin "2.3.0" } repositories [:mavenCentral] }')
    module = root / "core"
    source = module / "src/test/java/example/ExampleTest.java"
    source.parent.mkdir(parents=True)
    build = module / "tandoor.xdl"
    config = """jvmLibrary {
  testing { unit { heap "256m" systemProperties ["sample.value": "one=two"] } }
  testDependencies { unit { implementation ["junit:junit:4.13.2"] } }
}
"""
    build.write_text(config)
    source.write_text("""package example;
public class ExampleTest {
    private void record(String method) throws Exception {
        java.nio.file.Path file = java.nio.file.Path.of("../ran.txt");
        if (java.nio.file.Files.exists(file))
            java.nio.file.Files.writeString(file, method, java.nio.file.StandardOpenOption.APPEND);
    }
    @org.junit.Test public void first() throws Exception {
        record("first");
        org.junit.Assert.assertEquals("one=two", System.getProperty("sample.value"));
    }
    @org.junit.Test public void second() throws Exception { record("second"); }
}
""")
    ran = root / "ran.txt"
    ran.touch()
    original = source.read_text()
    prepared = prepare("prepared.tsv")
    incremental = prepare("incremental.tsv", "--locked", "--offline")
    assert prepared.read_bytes() == incremental.read_bytes()
    assert not ran.read_text() and not list((root / ".tandoor").rglob("results.txt"))
    run_first(incremental, "first")

    # Neither preparation nor a selected Axiom run can stand in for a passing suite.
    ran.write_text("")
    assert not export("cold.tsv")
    assert ran.read_text() in ("firstsecond", "secondfirst")
    assert prepared.read_bytes() == (root / "cold.tsv").read_bytes()
    assert export("cached.tsv")
    cached = root / "cached.tsv"
    assert cached.read_bytes() == (root / "cold.tsv").read_bytes()
    row, = cached.read_text().splitlines()
    assert row.split("\t")[:3] == [":core", "test", str(module)]

    # Preserve the class boundaries so a parser alone would see a passing suite.
    results, = (root / ".tandoor").rglob("results.txt")
    lines = results.read_text().splitlines(keepends=True)
    _, second = [line for line in lines if line.startswith("test\t")]
    lines.remove(second)
    results.write_text("".join(lines))
    assert not export("repaired.tsv")
    assert export("verified.tsv")
    for name in ("repaired.tsv", "verified.tsv"):
        assert (root / name).read_bytes() == cached.read_bytes()

    run_first(cached, "first")

    # An edited method must reach Axiom even with a previous full pass on disk.
    changed = original.replace('record("first")', 'record("edited")')
    source.write_text(changed)
    ran.write_text("")
    edited = prepare("edited.tsv")
    assert not ran.read_text()
    run_first(edited, "edited")
    incremental_classes = classes()

    # A prior pass for the old bytecode must not carry over to the new input.
    ran.write_text("")
    ordinary = subprocess.run(["tandoor", "test", ":core", "--once", "--json"],
                              cwd=root, text=True, capture_output=True, check=True, timeout=180)
    report = json.loads(ordinary.stdout)
    assert report["passed"] == 2 and not report["modules"][0]["same"], report
    assert ran.read_text() in ("editedsecond", "secondedited")

    source.write_text("invalid Java")
    prepare("broken.tsv", success=False)

    source.write_text(changed)
    shutil.rmtree(root / ".tandoor")
    clean = prepare("clean.tsv")
    assert clean.read_bytes() == edited.read_bytes()
    assert classes() == incremental_classes
    source.write_text(original)

    existing = root / "existing.tsv"
    existing.write_text("keep")
    export(existing.name, success=False)
    (root / "blocked.tsv.env").touch()
    export("blocked.tsv", success=False)
    export("partial.tsv", "--only", "ExampleTest.first", success=False)
    build.write_text(config.replace('heap "256m"', 'jvmArguments ["-Xss1m"]'))
    assert "cannot reproduce" in export("unsupported.tsv", success=False).stdout
    build.write_text(config)
    source.write_text(source.read_text().replace('record("second");', "org.junit.Assert.fail();"))
    assert json.loads(export("failed.tsv", success=False).stdout)["failed"] == 1
