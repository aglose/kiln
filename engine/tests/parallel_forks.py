#!/usr/bin/env python3
"""One module's tests in several processes: nothing lost, nothing twice, the same results as in one process. Needs no Android SDK."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from concurrent.futures import ThreadPoolExecutor
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET

TANDOOR = os.environ.get("TANDOOR") or shutil.which("tandoor") or str(Path(__file__).resolve().parents[1] / "target/release/tandoor")
JUNIT4 = 'implementation ["junit:junit:4.13.2"]'
JUNIT5 = '''implementation ["junit:junit:4.13.2", "org.junit.jupiter:junit-jupiter-api:5.10.2"]
      runtimeOnly ["org.junit.platform:junit-platform-launcher:1.10.2", "org.junit.vintage:junit-vintage-engine:5.10.2",
        "org.junit.jupiter:junit-jupiter-engine:5.10.2"]'''


class Project:
    def __init__(self, root, classes=8):
        self.root = Path(root)
        self.write("tandoor.xdl", 'project { name "forks", repositories [:mavenCentral], tools { kotlin "2.4.21" } }')
        self.write("lib/src/main/java/a/Main.java", "package a; public class Main {}")
        for i in range(classes):
            self.test(f"T{i}Test", f"Thread.sleep({900 if i == 5 else 60}); say();")

    def write(self, name, text):
        file = self.root / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def test(self, name, body, more=""):
        self.write(f"lib/src/test/java/a/{name}.java", f"""package a;
import java.nio.file.*;
public class {name} {{
  static void say() throws Exception {{
    String fork = System.getProperty("org.gradle.test.worker"), tmp = System.getProperty("java.io.tmpdir");
    Path seen = Path.of(System.getProperty("seen"));
    Files.createDirectories(seen);
    Files.createFile(seen.resolve("{name}"));   // Fails when a class runs twice.
    Files.createFile(Path.of(tmp).resolve("{name}"));
    Files.writeString(Path.of(System.getProperty("data")), "{name}\\n", StandardOpenOption.CREATE, StandardOpenOption.APPEND);
  }}
  @org.junit.Test public void one() throws Exception {{ {body} }}
  @org.junit.Test public void two() {{ }}
  @org.junit.Ignore @org.junit.Test public void later() {{ }}
  {more}
}}""")

    def build(self, options, libraries=JUNIT4):
        self.write("lib/tandoor.xdl", f"""jvmLibrary {{
  java 17
  testing {{ unit {{ {options}, systemProperties ["data": "{self.root}/data-{{fork}}", "seen": "{self.root}/seen"] }} }}
  testDependencies {{ unit {{ {libraries} }} }}
}}""")

    def run(self, *args, ok=True):
        shutil.rmtree(self.root / "seen", ignore_errors=True)
        for f in self.root.glob("data-*"):
            f.unlink()
        done = subprocess.run([TANDOOR, "test", "--json", "--once", *args], cwd=self.root, capture_output=True, text=True,
                              env=dict(os.environ, TANDOOR_THREADS="4"))
        self.report = json.loads(done.stdout)
        assert (done.returncode == 0) == self.report["ok"] == ok, (done.stdout, done.stderr)
        return self.report

    def cases(self):
        """What JUnit's XML says, which must agree with the summary."""
        out = []
        for f in Path(self.report["modules"][0]["xml"]).glob("*.xml"):
            for c in ET.parse(f).iter("testcase"):
                how = next((k for k in ("failure", "skipped") if c.find(k) is not None), "passed")
                out.append((c.get("classname"), c.get("name"), how))
        assert len(out) == len(set(out)), out
        return sorted(out)

    def shares(self):
        return {f.name: f.read_text().split() for f in self.root.glob("data-*")}


def junit4(root):
    p = Project(root)
    p.build("parallelForks 1")
    one = p.run()
    alone = p.cases()
    assert (one["passed"], one["skipped"]) == (16, 8) and list(p.shares()) == ["data-1"], one
    p.build("parallelForks 3")
    many = p.run("--again")
    assert (many["passed"], many["skipped"]) == (16, 8) and p.cases() == alone
    shares = p.shares()
    assert len(shares) == 3 and sorted(sum(shares.values(), [])) == [f"T{i}Test" for i in range(8)], shares
    # The slowest of the last run goes first, and its process gets fewer classes than the others.
    slow = next(s for s in shares.values() if "T5Test" in s)
    assert slow[0] == "T5Test" and len(slow) < max(map(len, shares.values())), shares
    # Passed before with the same input, however many processes there were.
    assert p.run()["modules"][0]["same"]
    assert p.run("--only", "T3Test.one")["passed"] == 1
    # Three processes of at most two classes are not enough for eight, so new ones start.
    p.build("parallelForks 3, forkEvery 2")
    assert p.run("--again")["passed"] == 16 and p.cases() == alone
    p.build("parallelForks 2, excludeClasses [\"**/T1*.class\"]")
    assert p.run()["passed"] == 14


def failures(root):
    p = Project(root, 6)
    p.build("parallelForks 3")
    p.test("BadTest", 'org.junit.Assert.fail("expected");')
    bad = p.run(ok=False)
    assert (bad["passed"], bad["failed"], bad["failures"][0]["class"]) == (13, 1, "a.BadTest"), bad
    # A process that dies takes no other class with it, and is never a success.
    for how in ("Runtime.getRuntime().halt(7);", "System.exit(0);"):
        p.test("BadTest", how)
        bad = p.run(ok=False)
        assert bad["passed"] == 12 and bad["failed"] >= 1, bad
        assert any("a.BadTest" in f["message"] for f in bad["failures"]), bad
    p.test("BadTest", "")
    assert p.run()["passed"] == 14
    assert p.run()["modules"][0]["same"]


def platform(root):
    p = Project(root, 4)
    p.write("lib/src/test/java/a/Fifth.java", """package a;
import org.junit.jupiter.api.*;
class Fifth {
  static int started;
  @BeforeAll static void once() { Assertions.assertEquals(1, ++started); }
  @Test void works() {}
  @Nested class Child { @Test void inside() {} }
  @TestFactory java.util.List<DynamicTest> made() { return java.util.List.of(DynamicTest.dynamicTest("a", () -> {}), DynamicTest.dynamicTest("b", () -> {})); }
}""")
    p.build("junitPlatform true, parallelForks 1", JUNIT5)
    assert p.run()["passed"] == 12
    alone = p.cases()
    p.build("junitPlatform true, parallelForks 3", JUNIT5)
    assert p.run("--again")["passed"] == 12 and p.cases() == alone and len(p.shares()) == 3
    assert p.run("--only", "Fifth.works")["passed"] == 1


if __name__ == "__main__":
    with TemporaryDirectory() as tmp, ThreadPoolExecutor() as pool:
        tmp = Path(tmp).resolve()
        for name, done in [(f.__name__, pool.submit(f, tmp / f.__name__)) for f in (junit4, failures, platform)]:
            done.result()
            print(name, "ok")
