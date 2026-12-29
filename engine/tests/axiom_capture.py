"""Run with tandoor, JDK 21 and Axiomatic 0.14.0 from AXIOM_HOME on PATH."""
import json
import os
import stat
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


def run(*args, success=True):
    result = subprocess.run(args, cwd=root, env=env, text=True, capture_output=True, timeout=120)
    assert (result.returncode == 0) == success, (args, result.stdout, result.stderr)
    return result.stdout


def test(*args, success=True):
    ran.write_text("")
    return run("tandoor", "test", ":core", "--once", "--json", *args, success=success)


def capture(name, *extra, success=True):
    output = test("--capture-axiom", name, "--axiom-home", env["AXIOM_HOME"], *extra, success=success)
    assert (root / name).exists() == success
    return output


def select(name):
    manifest = name + ".tsv"
    run("tandoor", "prepare-axiom", ":core", "--once", "--output", manifest)
    run("axiom", "select", "--repo", ".", "--golden", "golden.axb",
        "--manifest", manifest, "--out", name)
    selected = (root / name).read_text().splitlines()
    print(f"{name}: {len(selected)}/2 selected", selected)
    return selected


with TemporaryDirectory() as directory:
    root = Path(directory).resolve()
    env = dict(os.environ, JAVA_TOOL_OPTIONS="-XX:ActiveProcessorCount=2 -Xmx256m",
               TANDOOR_OUT=str(root / "build/classes/tandoor"))
    (root / "tandoor.xdl").write_text('project { name "sample" tools { kotlin "2.3.0" } repositories [:mavenCentral] }')
    production = root / "core/src/main/java/example/Price.java"
    suite = root / "core/src/test/java/example/PriceTest.java"
    for source in (production, suite):
        source.parent.mkdir(parents=True)
    (root / "core/tandoor.xdl").write_text("""jvmLibrary {
  testing { unit { heap "256m" } }
  testDependencies { unit { implementation ["junit:junit:4.13.2"] } }
}
""")
    production.write_text("package example; public class Price { public static int fee() { return 1; } }")
    production.with_name("Tax.java").write_text("package example; public class Tax { public static int rate() { return 5; } }")
    suite.write_text("""package example;
public class PriceTest {
    @org.junit.Test public void fee() throws Exception {
        java.nio.file.Files.writeString(java.nio.file.Path.of("../ran.txt"), "a",
            java.nio.file.StandardOpenOption.APPEND);
        org.junit.Assert.assertTrue(Price.fee() > 0);
    }
}
""")
    suite.with_name("TaxTest.java").write_text("""package example;
public class TaxTest {
    @org.junit.Test public void rate() throws Exception {
        java.nio.file.Files.writeString(java.nio.file.Path.of("../ran.txt"), "b",
            java.nio.file.StandardOpenOption.APPEND);
        org.junit.Assert.assertEquals(5, Tax.rate());
    }
}
""")
    ran = root / "ran.txt"
    # With .tandoor, Axiom 0.14.0 reported a successful snapshot of zero classes.
    output = env.pop("TANDOOR_OUT")
    for invalid in (None, "build/classes/tandoor", str(root / "other/build/classes/tandoor")):
        if invalid is not None:
            env["TANDOOR_OUT"] = invalid
        assert "TANDOOR_OUT" in capture("invalid", success=False)
    env["TANDOOR_OUT"] = output
    assert json.loads(test())["passed"] == 2
    assert json.loads(test())["modules"][0]["same"] and not ran.read_text()

    # Even with a warm ordinary cache both methods must execute under the agent.
    assert json.loads(capture("baseline"))["passed"] == 2
    assert sorted(ran.read_text()) == ["a", "b"]
    assert json.loads(test())["modules"][0]["same"] and not ran.read_text()
    snapshot = ["axiom", "snapshot", "--repo", ".", "--manifest", "baseline/classpaths.tsv",
                "--witness-dir", "baseline/witnesses"]
    run(*snapshot, "--out", "golden.axg")
    run("axiom", "pack", "--golden", "golden.axg", "--out", "golden.axb")
    baseline = root / "baseline"
    assert stat.S_IMODE(baseline.stat().st_mode) == 0o700
    for path in baseline.rglob("*"):
        if path.is_file():
            assert stat.S_IMODE(path.stat().st_mode) == 0o600, path.name
    witness, = (baseline / "witnesses").glob("*.jsonl")
    first, second = witness.read_text().splitlines()
    assert {json.loads(line)["test"] for line in (first, second)} == {
        "example.PriceTest#fee", "example.TaxTest#rate"
    }
    witness.write_text(first + "\n")
    run(*snapshot, "--out", "broken.axg", success=False)

    assert select("unchanged") == []
    production.write_text(production.read_text().replace("return 1", "return 2"))
    selected = select("edited")
    assert selected == ["example.PriceTest#fee"], selected

    # A successful capture cannot stand in for the first ordinary run after an edit.
    capture("fresh")
    assert not json.loads(test())["modules"][0]["same"]
    assert sorted(ran.read_text()) == ["a", "b"]
    capture("partial", "--only", "PriceTest.fee", success=False)
    # Simulate a test JVM that passes but loses the agent output at shutdown.
    original = suite.read_text()
    suite.write_text(original.replace("org.junit.Assert.assertTrue", """
        for (String arg : java.lang.management.ManagementFactory.getRuntimeMXBean().getInputArguments()) {
            if (arg.startsWith("-javaagent:") && arg.contains("/axiom-agent-all.jar=")) {
                String file = arg.split(",out=", 2)[1].split(",", 2)[0];
                if (file.endsWith(".jsonl")) new java.io.File(file).deleteOnExit();
            }
        }
        org.junit.Assert.assertTrue"""))
    missing = capture("missing", success=False)
    assert "incomplete Axiom recording" in missing and sorted(ran.read_text()) == ["a", "b"], missing
    suite.write_text(original)
    production.write_text(production.read_text().replace("return 2", "return 0"))
    assert json.loads(capture("failed", success=False))["failed"] == 1
