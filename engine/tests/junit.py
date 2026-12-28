"""Run with tandoor on PATH and the Android SDK set up, as in the example CI job."""
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET


def run(*args, success=True):
    result = subprocess.run(["tandoor", "test", "--json", "--once", *args], cwd=root,
                            stdout=subprocess.PIPE, text=True)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    return report


with TemporaryDirectory() as directory:
    root = Path(directory) / "example"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".tandoor", "tandoor.lock"))
    module = root / "greeting"
    build = module / "tandoor.xdl"
    build.write_text("""androidLibrary {
  namespace "tandoor.example.greeting"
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
    @Test void works() { Assertions.assertNull(System.setProperty("tandoor.test.marker", "set")); }
    @Nested class Child { @Test void nested() {} }
}
""")
    (fifth.parent / "Sixth.java").write_text("""public class Sixth {
    @org.junit.Test public void works() {
        org.junit.Assert.assertNull(System.setProperty("tandoor.test.marker", "set"));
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
  namespace "tandoor.example.greeting"
  testing { unit { includeClasses ["**/*.class"], excludeClasses ["Sixth.class"] } }
  testDependencies { unit { implementation [:libs.junit] } }
}
""")
    assert run()["passed"] == 2
    build.write_text(build.read_text().replace('excludeClasses ["Sixth.class"]', 'excludeClasses []'))
    assert run()["passed"] == 3

    # JUnit 5 @Tag expressions, includeTests/excludeTests, forkEvery, and cache invalidation.
    fifth.write_text("""import org.junit.jupiter.api.*;
class Fifth {
    @Test @Tag("fast") void fastWork() {}
    @Test @Tag("fast") @Tag("slow") void bothTags() {}
    @Test @Tag("slow") void slowWork() {}
    @Nested @Tag("slow") class Child { @Test void nestedSlow() {} }
}
""")
    (fifth.parent / "Sixth.java").unlink()
    junit5_base = """androidLibrary {
  namespace "tandoor.example.greeting"
  testing { unit { junitPlatform true, OPTIONS } }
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
"""
    build.write_text(junit5_base.replace("OPTIONS", 'includeTags ["fast"], excludeTags ["slow"]'))
    r = run()
    assert r["passed"] == 1 and not r["modules"][0]["same"], r
    # Unchanged filter hits cache.
    r2 = run()
    assert r2["passed"] == 1 and r2["modules"][0]["same"], r2
    # Changing tags invalidates cache; tag expressions work natively.
    build.write_text(junit5_base.replace("OPTIONS", 'includeTags ["fast & !slow"]'))
    r3 = run()
    assert r3["passed"] == 1 and not r3["modules"][0]["same"], r3
    build.write_text(junit5_base.replace("OPTIONS", 'includeTags ["slow"], forkEvery 1'))
    assert run()["passed"] == 3
    # includeTests / excludeTests with nested classes and exclusions winning.
    build.write_text(junit5_base.replace("OPTIONS", 'includeTests ["Fifth*"], excludeTests ["Fifth.Child.*", "Fifth.slowWork"]'))
    r4 = run()
    assert r4["passed"] == 2 and not r4["modules"][0]["same"], r4
    assert run()["modules"][0]["same"]
    build.write_text(junit5_base.replace("OPTIONS", 'includeTests ["Fifth*"], excludeTests ["Fifth.slowWork"], forkEvery 1'))
    r5 = run()
    assert r5["passed"] == 3 and not r5["modules"][0]["same"], r5
    # Mismatched JUnit 4 categories on JUnit Platform must fail loudly.
    build.write_text(junit5_base.replace("OPTIONS", 'includeCategories ["Fast"]'))
    assert "JUnit 4" in str(run(success=False)["broken"])

    # JUnit 4 @Category (including subtype inheritance & class/method annotations) and name filters.
    fifth.unlink()
    cat_dir = module / "src/test/java/cats"
    cat_dir.mkdir(parents=True, exist_ok=True)
    (cat_dir / "Markers.java").write_text("""package cats;
public final class Markers {
    public interface Fast {}
    public interface VeryFast extends Fast {}
    public interface Slow {}
}
""")
    (cat_dir / "CategorizedTest.java").write_text("""package cats;
import org.junit.Test;
import org.junit.experimental.categories.Category;

@Category(Markers.Fast.class)
public class CategorizedTest {
    @Test public void fastDefault() {}
    @Test @Category(Markers.Slow.class) public void fastAndSlow() {}
}
""")
    (cat_dir / "SubCategoryTest.java").write_text("""package cats;
import org.junit.Test;
import org.junit.experimental.categories.Category;

public class SubCategoryTest {
    @Test @Category(Markers.VeryFast.class) public void subFast() {}
    @Test @Category(Markers.Slow.class) public void slowOnly() {}
    @Test public void untagged() {}
}
""")
    junit4_base = """androidLibrary {
  namespace "tandoor.example.greeting"
  testing { unit { OPTIONS } }
  testDependencies { unit { implementation [:libs.junit] } }
}
"""
    build.write_text(junit4_base.replace("OPTIONS", 'includeCategories ["cats.Markers$Fast"], excludeCategories ["cats.Markers$Slow"]'))
    c1 = run()
    assert c1["passed"] == 2 and not c1["modules"][0]["same"], c1
    assert run()["modules"][0]["same"]
    build.write_text(junit4_base.replace("OPTIONS", 'includeCategories ["cats.Markers$Fast"]'))
    c2 = run()
    assert c2["passed"] == 3 and not c2["modules"][0]["same"], c2
    build.write_text(junit4_base.replace("OPTIONS", 'includeTests ["cats.*"], excludeTests ["*Slow*", "*slow*", "*untagged*"]'))
    c3 = run()
    assert c3["passed"] == 2 and not c3["modules"][0]["same"], c3
    assert run()["modules"][0]["same"]
    # Mismatched JUnit Platform tags on JUnit 4 must fail loudly.
    build.write_text(junit4_base.replace("OPTIONS", 'includeTags ["fast"]'))
    assert "JUnit Platform" in str(run(success=False)["broken"])

    # Clean up category test sources before testFixtures end-to-end verification.
    shutil.rmtree(cat_dir)

    # End-to-end src/testFixtures: JVM library + Android library + transitive testFixturesApi
    # + testFixturesImplementation + resources + incremental invalidation + clean parity.
    core = root / "core"
    (core / "src/main/kotlin/core").mkdir(parents=True)
    (core / "src/testFixtures/kotlin/core").mkdir(parents=True)
    (core / "src/testFixtures/resources").mkdir(parents=True)
    (core / "src/test/kotlin/core").mkdir(parents=True)
    (core / "tandoor.xdl").write_text("""jvmLibrary {
  testing { fixtures {} }
  testDependencies {
    fixtures {
      implementation ["org.hamcrest:hamcrest-core:1.3"]
    }
    unit {
      implementation [:libs.junit]
    }
  }
}
""")
    (core / "src/main/kotlin/core/Core.kt").write_text("""package core
internal fun secretPrefix(): String = "core"
fun formatCore(name: String): String = "${secretPrefix()}:$name"
""")
    (core / "src/testFixtures/kotlin/core/CoreFixture.kt").write_text("""package core
import org.hamcrest.CoreMatchers.equalTo
object CoreFixture {
    fun sample(name: String): String = "${secretPrefix()}-fixture:$name"
    fun matches(a: String, b: String): Boolean = equalTo(a).matches(b)
    fun resourceText(): String = CoreFixture::class.java.getResource("/core-fixture.txt")!!.readText().trim()
}
""")
    (core / "src/testFixtures/resources/core-fixture.txt").write_text("core-v1\n")
    (core / "src/test/kotlin/core/CoreSelfTest.kt").write_text("""package core
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
class CoreSelfTest {
    @Test fun ownTestSeesOwnFixtures() {
        assertEquals("core-fixture:self", CoreFixture.sample("self"))
        assertTrue(CoreFixture.matches("ok", "ok"))
        assertEquals("core-v1", CoreFixture.resourceText())
    }
}
""")

    (module / "src/testFixtures/kotlin/tandoor/example/greeting").mkdir(parents=True)
    (module / "src/testFixtures/resources").mkdir(parents=True)
    (module / "src/testFixtures/res/values").mkdir(parents=True)
    build.write_text("""androidLibrary {
  namespace "tandoor.example.greeting"
  testing {
    unit { includeAndroidResources true }
    fixtures { androidResources true }
  }
  testDependencies {
    fixtures {
      api [{ testFixtures :projects.core }]
    }
    unit {
      implementation [:libs.junit]
    }
  }
}
""")
    (module / "src/testFixtures/res/values/strings.xml").write_text("""<resources>
  <string name="fixture_greeting">res-v1</string>
</resources>
""")
    (module / "src/testFixtures/kotlin/tandoor/example/greeting/GreetingFixture.kt").write_text("""package tandoor.example.greeting
import core.CoreFixture
import tandoor.example.greeting.testFixtures.R
object GreetingFixture {
    fun label(who: String): String = "fixture-v1:${CoreFixture.sample(who)}"
    fun resource(): String = GreetingFixture::class.java.getResource("/greeting-fixture.txt")!!.readText().trim()
    fun androidResId(): Int = R.string.fixture_greeting
}
""")
    (module / "src/test/kotlin/tandoor/example/greeting").mkdir(parents=True, exist_ok=True)
    (module / "src/test/kotlin/tandoor/example/greeting/GreetingFixtureResTest.kt").write_text("""package tandoor.example.greeting
import org.junit.Assert.assertTrue
import org.junit.Test
class GreetingFixtureResTest {
    @Test fun linkedFixtureAndroidResourceHasNonZeroId() {
        assertTrue(GreetingFixture.androidResId() != 0)
    }
}
""")
    (module / "src/testFixtures/resources/greeting-fixture.txt").write_text("greet-v1\n")

    app = root / "app"
    (app / "tandoor.xdl").write_text((app / "tandoor.xdl").read_text().rstrip()[:-1] + """
  testDependencies {
    unit {
      implementation [
        :libs.junit,
        { testFixtures :projects.greeting },
      ]
    }
  }
}
""")
    (app / "src/test/kotlin/tandoor/example").mkdir(parents=True)
    (app / "src/test/kotlin/tandoor/example/AppFixtureTest.kt").write_text("""package tandoor.example
import core.CoreFixture
import tandoor.example.greeting.GreetingFixture
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
class AppFixtureTest {
    @Test fun usesAndroidAndTransitiveJvmTestFixtures() {
        assertEquals("fixture-v1:core-fixture:app", GreetingFixture.label("app"))
        assertEquals("greet-v1", GreetingFixture.resource())
        assertEquals("core-v1", CoreFixture.resourceText())
        assertEquals(0, GreetingFixture.androidResId())
        assertTrue(CoreFixture.matches("a", "a"))
    }
}
""")

    tf1 = run()
    by_mod = {m["module"]: m for m in tf1["modules"]}
    assert set(by_mod) == {":app", ":core", ":greeting"}, by_mod
    assert by_mod[":app"]["passed"] == 1 and by_mod[":core"]["passed"] == 1 and by_mod[":greeting"]["passed"] == 3
    assert all(not m["same"] for m in tf1["modules"])

    # Repeat run with no changes must hit cache for all modules.
    tf2 = run()
    assert all(m["same"] for m in tf2["modules"]), tf2

    # Editing a testFixtures resource must invalidate dependent tests without recompiling.
    (module / "src/testFixtures/resources/greeting-fixture.txt").write_text("greet-v2\n")
    (app / "src/test/kotlin/tandoor/example/AppFixtureTest.kt").write_text(
        (app / "src/test/kotlin/tandoor/example/AppFixtureTest.kt").read_text().replace("greet-v1", "greet-v2")
    )
    tf3 = run()
    by_mod3 = {m["module"]: m for m in tf3["modules"]}
    assert not by_mod3[":app"]["same"] and by_mod3[":core"]["same"], by_mod3

    # Editing a testFixtures method body must recompile the fixture and re-run dependent tests.
    (module / "src/testFixtures/kotlin/tandoor/example/greeting/GreetingFixture.kt").write_text(
        (module / "src/testFixtures/kotlin/tandoor/example/greeting/GreetingFixture.kt").read_text().replace("fixture-v1", "fixture-v2")
    )
    assert not run(":app", success=False)["ok"]
    (app / "src/test/kotlin/tandoor/example/AppFixtureTest.kt").write_text(
        (app / "src/test/kotlin/tandoor/example/AppFixtureTest.kt").read_text().replace("fixture-v1", "fixture-v2")
    )
    tf4 = run()
    assert tf4["passed"] == 5, tf4

    # Editing a transitive JVM testFixtures signature (ABI change) must propagate cleanly.
    (core / "src/testFixtures/kotlin/core/CoreFixture.kt").write_text(
        (core / "src/testFixtures/kotlin/core/CoreFixture.kt").read_text().replace(
            'fun resourceText(): String', 'fun extra(): Int = 42\n    fun resourceText(): String'
        )
    )
    (app / "src/test/kotlin/tandoor/example/AppFixtureTest.kt").write_text(
        (app / "src/test/kotlin/tandoor/example/AppFixtureTest.kt").read_text().replace(
            'assertTrue(CoreFixture.matches("a", "a"))',
            'assertTrue(CoreFixture.matches("a", "a"))\n        assertEquals(42, CoreFixture.extra())'
        )
    )
    assert run()["passed"] == 5

    # Clean vs incremental byte-for-byte parity across testFixtures and dependent test classes.
    clean = Path(directory) / "clean"
    shutil.copytree(root, clean, ignore=shutil.ignore_patterns(".tandoor"))
    clean_res = subprocess.run(["tandoor", "test", "--json", "--once"], cwd=clean, stdout=subprocess.PIPE, text=True)
    clean_report = json.loads(clean_res.stdout)
    assert clean_res.returncode == 0 and clean_report["ok"] and clean_report["passed"] == 5, clean_report

    def class_bytes(base, sub):
        folder = base / ".tandoor/debug" / sub
        return {str(p.relative_to(folder)): p.read_bytes() for p in sorted(folder.rglob("*.class"))}

    for sub in ["core@testFixtures", "greeting@testFixtures", "core@test", "app@test"]:
        inc_classes = class_bytes(root, sub)
        clean_classes = class_bytes(clean, sub)
        assert inc_classes and inc_classes == clean_classes, f"clean vs incremental mismatch in {sub}: {sorted(inc_classes)} vs {sorted(clean_classes)}"
