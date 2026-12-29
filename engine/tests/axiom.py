"""Run with tandoor and Axiomatic 0.14.0 on PATH, using JDK 21."""
import json
import os
from pathlib import Path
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
    assert not export("cold.tsv")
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

    # Ask for just one method and check both the request outcome and actual execution.
    # Axiom can report the requested ID even when falling back to a whole class.
    ran = root / "ran.txt"
    ran.touch()
    requested = "example.ExampleTest#first"
    subprocess.run(["axiom", "run", "--manifest", str(cached), "--tests", requested,
                    "--threads", "1", "--worker-heap", "256m", "--heavy-heap", "256m",
                    "--strict-reconcile",
                    "--reconcile-out", "requests.tsv", "--junit-xml", "executed"],
                   cwd=root, check=True, timeout=60,
                   env=dict(os.environ, JAVA_TOOL_OPTIONS="-XX:ActiveProcessorCount=2 -Xmx256m"))
    assert ran.read_text() == "first"
    outcome, = (root / "requests.tsv").read_text().splitlines()[1:]
    assert outcome.split("\t")[:2] == [requested, "passed"], outcome
    cases = [(case.attrib["classname"], case.attrib["name"])
             for xml in (root / "executed").rglob("*.xml")
             for case in ET.parse(xml).iter("testcase")]
    assert cases == [("example.ExampleTest", "first")], cases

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
