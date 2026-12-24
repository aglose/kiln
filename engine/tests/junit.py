"""Run with kiln on PATH and the Android SDK set up, as in the example CI job."""
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET


def run(*args, success=True):
    result = subprocess.run(["kiln", "test", "--json", "--once", *args], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


with TemporaryDirectory() as directory:
    root = Path(directory) / "example"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".kiln", "kiln.lock"))
    module = root / "greeting"
    build = module / "kiln.xdl"
    build.write_text("""androidLibrary {
  namespace "kiln.example.greeting"
  testing { unit { junitPlatform true } }
  testDependencies {
    unit {
      implementation [:libs.junit, "org.junit.jupiter:junit-jupiter-api:5.10.2"]
      runtimeOnly [
        "org.junit.platform:junit-platform-launcher:1.10.2",
        "org.junit.vintage:junit-vintage-engine:5.10.2",
        "org.junit.jupiter:junit-jupiter-engine:5.10.2",
      ]
    }
  }
}
""")
    fifth = module / "src/test/java/Fifth.java"
    fifth.parent.mkdir(exist_ok=True)
    fifth.write_text("""import org.junit.jupiter.api.*;
class Fifth {
    @Test void works() {}
    @Test @Disabled void later() {}
    @Nested class Child { @Test void broken() { Assertions.fail("expected failure"); } }
}
""")
    mixed = run(success=False)
    assert (mixed["passed"], mixed["failed"], mixed["skipped"]) == (3, 1, 1), mixed
    assert mixed["failures"][0]["at"] == "Fifth.java:5", mixed
    xml = Path(mixed["modules"][0]["xml"])
    assert sum(len(ET.parse(p).findall("testcase")) for p in xml.glob("TEST-*.xml")) == 5
    assert run("--only", "Fifth.works")["passed"] == 1
    # Compiled class paths, independent from --only method selection.
    platform = build.read_text()
    build.write_text(platform.replace("junitPlatform true", 'junitPlatform true, excludeClasses ["**/Fifth*.class"]'))
    assert run()["passed"] == 2
    build.write_text(platform.replace("junitPlatform true", 'junitPlatform true, includeClasses ["**/Fifth*.class"]'))
    assert run(success=False)["failed"] == 1
    build.write_text(platform)
    # The two test classes deliberately share a property name. They only pass
    # together if the launcher starts a fresh JVM for the second class.
    fifth.write_text("""import org.junit.jupiter.api.*;
class Fifth {
    @Test void works() { Assertions.assertNull(System.setProperty("kiln.test.marker", "set")); }
    @Nested class Child { @Test void nested() {} }
}
""")
    (fifth.parent / "Sixth.java").write_text("""public class Sixth {
    @org.junit.Test public void works() {
        org.junit.Assert.assertNull(System.setProperty("kiln.test.marker", "set"));
    }
}
""")
    assert run(success=False)["failed"] == 1
    build.write_text(build.read_text().replace("junitPlatform true", "junitPlatform true, forkEvery 1"))
    assert run()["passed"] == 5
    assert run("--only", "Sixth.works")["passed"] == 1
    batched = build.read_text()
    build.write_text(batched.replace("forkEvery 1", 'forkEvery 1, excludeClasses ["Sixth.class"]'))
    assert run()["passed"] == 4
    build.write_text(batched)
    # With the engine removed, the two passing JUnit 4 tests cannot mask the missing tests.
    build.write_text(build.read_text().replace('"org.junit.jupiter:junit-jupiter-engine:5.10.2",', ''))
    assert "junit-jupiter-engine" in str(run(success=False)["broken"])

    # The standalone JUnit 4 runner must filter before grouping classes into JVMs.
    fifth.unlink()
    build.write_text("""androidLibrary {
  namespace "kiln.example.greeting"
  testing { unit { includeClasses ["**/*.class"], excludeClasses ["Sixth.class"] } }
  testDependencies { unit { implementation [:libs.junit] } }
}
""")
    assert run()["passed"] == 2
    build.write_text(build.read_text().replace('excludeClasses ["Sixth.class"]', 'excludeClasses []'))
    assert run()["passed"] == 3
