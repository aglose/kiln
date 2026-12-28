"""K2 kapt on JVM and Android, including test processors and a live Gradle import."""
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aidl_apt import tandoor, tandoor_bin, tandoor_env, sha256, tree_hashes
from splits_locale import find_gradle


def write(root, name, text):
    file = root / name
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text, encoding="utf-8")
    return file


def processor(root, module, name, marker):
    write(root, f"{module}/src/main/resources/META-INF/services/javax.annotation.processing.Processor",
          f"gen.{name}\n")
    return write(root, f"{module}/src/main/java/gen/{name}.java", r'''package gen;

import java.io.*;
import java.nio.file.*;
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.element.*;
import javax.tools.StandardLocation;

@SupportedAnnotationTypes("*")
@SupportedOptions({"test.greeting", "kapt.kotlin.generated"})
@SupportedSourceVersion(javax.lang.model.SourceVersion.RELEASE_17)
public class PROCESSOR extends AbstractProcessor {
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        for (Element e : round.getRootElements()) {
            if (!(e instanceof TypeElement type)) continue;
            for (AnnotationMirror a : type.getAnnotationMirrors()) {
                if (!a.getAnnotationType().toString().equals("sample.MARKER")) continue;
                String name = type.getSimpleName().toString();
                String message = processingEnv.getOptions().get("test.greeting") + ":" +
                    a.getElementValues().values().iterator().next().getValue();
                try {
                    Filer filer = processingEnv.getFiler();
                    try (Writer out = filer.createSourceFile("sample." + name + "Java", e).openWriter()) {
                        out.write("package sample; public class " + name +
                                  "Java { public static String get(){ return \"" + message + "\"; } }");
                    }
                    Path dir = Path.of(processingEnv.getOptions().get("kapt.kotlin.generated"));
                    Files.createDirectories(dir);
                    Files.writeString(dir.resolve(name + "KtGen.kt"),
                        "package sample\nobject " + name + "KtGen { fun get() = " + name + "Java.get() }\n");
                    try (Writer out = filer.createResource(StandardLocation.CLASS_OUTPUT, "", name + ".txt", e).openWriter()) {
                        out.write(message);
                    }
                } catch (IOException ex) { throw new UncheckedIOException(ex); }
            }
        }
        return false;
    }
}
'''.replace("PROCESSOR", name).replace("MARKER", marker))


def sources(root):
    proc = processor(root, "processor", "Gen", "Make")
    processor(root, "testproc", "UnitGen", "UnitMake")
    main = write(root, "lib/src/main/kotlin/Lib.kt", '''package sample
annotation class Make(val text: String)
@Make("main") class Lib { fun read() = LibKtGen.get() }
''')
    write(root, "lib/src/main/java/sample/Consumer.java", '''package sample;
@Make(text = "java") public class Consumer {
    public static String read() { return ConsumerKtGen.INSTANCE.get(); }
}
''')
    test = write(root, "lib/src/test/kotlin/Checks.kt", '''package sample
import org.junit.Test
import org.junit.Assert.assertEquals
annotation class UnitMake(val text: String)
@UnitMake("unit") class UnitTarget
@Make("inherited") class More
class Checks {
    @Test fun generated() {
        assertEquals("x=y,z:main", Lib().read())
        assertEquals("x=y,z:java", Consumer.read())
        assertEquals("x=y,z:unit", UnitTargetKtGen.get())
        assertEquals("x=y,z:inherited", MoreJava.get())
        assertEquals("x=y,z:unit", javaClass.getResource("/UnitTarget.txt")!!.readText())
        assertEquals("x=y,z:main", javaClass.getResource("/Lib.txt")!!.readText())
    }
}
''')
    return main, test, proc


def project(root, version="2.3.0"):
    write(root, "tandoor.xdl", f'''project {{
  name "kapt"
  tools {{ kotlin "{version}", androidBuildTools "36.0.0" }}
  defaults [Module {{ java 17 }}, Android {{ compileSdk 36, minSdk 24 }}]
}}''')
    for name in ["processor", "testproc"]:
        write(root, name + "/tandoor.xdl", "jvmLibrary { kotlin { addStdlib false } }")
    write(root, "lib/tandoor.xdl", '''jvmLibrary {
  kotlin { kapt { arguments ["test.greeting": "x=y,z"], correctErrorTypes true } }
  dependencies { kapt [:projects.processor] }
  testDependencies { unit {
    kapt [:projects.testproc]
    implementation ["junit:junit:4.13.2"]
  } }
}''')
    write(root, "app/tandoor.xdl", '''androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  kotlin { kapt { arguments ["test.greeting": "app"] } }
  dependencies { implementation [:projects.lib] }
  buildTypes [debug: { dependencies { kapt [:projects.processor] } }]
  testing { unit { separateKapt true } }
  testDependencies { unit { kapt [:projects.testproc], implementation ["junit:junit:4.13.2"] } }
}''')
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    write(root, "app/src/main/kotlin/App.kt", '''package sample
@Make("android") class App { fun read() = Lib().read() + AppKtGen.get() }
''')
    write(root, "app/src/test/kotlin/AppCheck.kt", '''package sample
annotation class UnitMake(val text: String)
@UnitMake("app-test") class AppTarget
class AppCheck {
    @org.junit.Test fun run() {
        org.junit.Assert.assertEquals("app:app-test", AppTargetKtGen.get())
        org.junit.Assert.assertTrue(App().read().endsWith("android"))
    }
}
''')
    return sources(root)


def check_build(root):
    main, test, proc = project(root)
    stale = write(root, "lib/src/main/kotlin/Temp.kt", 'package sample\n@Make("temp") class Temp')
    cold = tandoor(root, "build", "--once")
    assert {":app kapt", ":lib kapt"} <= {s["step"] for s in cold["steps"]}, cold
    apk = Path(cold["apk"])
    with ZipFile(root / apk) as z:
        assert z.read("Lib.txt") == b"x=y,z:main"
        assert z.read("App.txt") == b"app:android"
        assert "UnitTarget.txt" not in z.namelist()
    flags = ("--once", "--locked", "--offline")
    initial = sha256(root / apk)
    warm = tandoor(root, "build", *flags)
    assert not warm["steps"], warm
    assert tandoor(root, "test", "--once")["passed"] == 2
    lock = (root / "tandoor.lock").read_text()
    for part in ["[tool kapt]\norg.jetbrains.kotlin:kotlin-annotation-processing-embeddable:2.3.0",
                 "[kapt :lib]\n:processor", "[kapt :lib@test]\n:processor\n:testproc", "[kapt :app debug]\n:processor",
                 "[kapt :app@test debug]\n:testproc"]:
        assert part in lock, part

    def outputs(folder):
        return {f"{module}/{part}": tree_hashes(folder / "debug" / module / part)
                for module in ["app", "app@test", "lib", "lib@test"] for part in ["javac", "kotlin", "kapt/classes"]}

    def compare_clean(label):
        env = {"TANDOOR_OUT": str(root.parent / label)}
        edited = tandoor(root, "build", *flags)
        assert ":lib kapt" in {s["step"] for s in edited["steps"]}, edited
        result = sha256(root / edited["apk"])
        assert tandoor(root, "test", *flags)["passed"] == 2
        clean = tandoor(root, "build", *flags, env=env)
        assert sha256(root / clean["apk"]) == result
        assert tandoor(root, "test", *flags, env=env)["passed"] == 2
        assert outputs(root / ".tandoor") == outputs(Path(env["TANDOOR_OUT"]))
        return result

    baseline = outputs(root / ".tandoor")
    config = root / "lib/tandoor.xdl"
    originals = {p: p.read_text() for p in [main, test, proc, config, stale]}
    config.write_text(originals[config].replace("correctErrorTypes true",
                                               'correctErrorTypes true, javacOptions ["-Xmaxerrs": "128"]'))
    assert compare_clean("clean-limits") == initial
    config.write_text(originals[config])
    main.write_text(originals[main].replace('"main"', '"changed"'))
    test.write_text(originals[test].replace(":main", ":changed").replace('"unit"', '"newunit"').replace(":unit", ":newunit"))
    stale.unlink()
    changed = compare_clean("clean-edit")
    assert changed != initial
    assert not list((root / ".tandoor/debug/lib").rglob("Temp*"))
    proc.write_text(originals[proc].replace(' + ":" +', ' + "!" +'))
    test.write_text(test.read_text().replace("x=y,z:", "other:").replace("other:changed", "other!changed")
                    .replace("other:inherited", "other!inherited").replace("other:java", "other!java"))
    config.write_text(originals[config].replace("x=y,z", "other"))
    assert compare_clean("clean-proc") != changed
    for path, text in originals.items():
        path.write_text(text)
    assert compare_clean("clean-revert") == initial
    assert outputs(root / ".tandoor") == baseline
    print("Android and JVM kapt edit, removal, processor/options change and revert parity passed", flush=True)


def check_import(root, gradle):
    _, _, proc = sources(root)
    write(root, "settings.gradle.kts", '''pluginManagement { repositories { mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { mavenCentral() } }
rootProject.name = "kapt-import"
include(":lib", ":processor", ":testproc")
''')
    for name in ["processor", "testproc"]:
        write(root, name + "/build.gradle.kts", "plugins { `java-library` }")
    write(root, "lib/build.gradle.kts", '''plugins {
    kotlin("jvm") version "2.4.21"
    kotlin("kapt") version "2.4.21"
}
kapt {
    correctErrorTypes = true
    useBuildCache = false
    javacOptions {
        option("-Xmaxerrs", "1")
        option("-Xmaxwarns", "3")
        option("-parameters")
        option("-Xlint:-processing")
        option("-Xdiags:verbose")
        option("-encoding", "UTF-8")
    }
    arguments { arg("test.greeting", "x=y,z") }
}
dependencies {
    kapt(project(":processor"))
    kaptTest(project(":testproc"))
    testImplementation("junit:junit:4.13.2")
}
''')
    env = tandoor_env({"PATH": str(gradle.parent) + os.pathsep + os.environ["PATH"]})
    gradle_test = [str(gradle), ":lib:test", "-q", "--no-configuration-cache"]
    subprocess.run(gradle_test, cwd=root, env=env, check=True)
    result = subprocess.run([tandoor_bin(), "import"], cwd=root, text=True, capture_output=True, env=env)
    assert result.returncode == 0 and "versions, files and order" in result.stdout, (result.stdout, result.stderr)
    model = root / ".tandoor/gradle.json"
    snapshot = json.loads(model.read_text())
    assert snapshot["gradle"] == "9.9.4"
    assert tandoor(root, "check", "--model", str(model), "--offline")["variant"] == "main"
    lib = next(m for m in snapshot["modules"] if m["path"] == ":lib")
    assert lib["tasks"]["kapt"]["javacOptions"] == {
        "-Xmaxerrs": "1", "-Xmaxwarns": "3", "-parameters": "", "-Xlint:-processing": "",
        "-Xdiags:verbose": "", "-encoding": "UTF-8",
    }
    assert "[gaps]" not in (root / "tandoor.lock").read_text()
    assert tandoor(root, "test", ":lib", "--once", "--locked")["passed"] == 1

    # Both compilers must stop reporting processor errors at the imported limit.
    proc.write_text(proc.read_text().replace("String name = type", """
                for (int i = 1; i <= 3; i++)
                    processingEnv.getMessager().printMessage(javax.tools.Diagnostic.Kind.ERROR, "kapt-error-" + i);
                String name = type"""))
    failed = subprocess.run(gradle_test, cwd=root, env=env, text=True, capture_output=True)
    diagnostics = failed.stdout + failed.stderr
    assert failed.returncode and "kapt-error-1" in diagnostics and "kapt-error-2" not in diagnostics, diagnostics
    broken = tandoor(root, "test", ":lib", "--once", "--locked", ok=False)["broken"]
    assert [e["message"] for b in broken if b["step"] == ":lib kapt" for e in b["errors"]] == ["kapt-error-1"], broken

    lib["tasks"]["kapt"]["javacOptions"]["-Xmaxerrs"] = "2"
    changed = write(root, "changed.json", json.dumps(snapshot))
    mismatch = subprocess.run([tandoor_bin(), "import", "--model", changed], cwd=root, text=True, capture_output=True, env=env)
    assert mismatch.returncode and "kapt javacOptions" in mismatch.stderr, (mismatch.stdout, mismatch.stderr)
    script = root / "lib/build.gradle.kts"
    original = script.read_text()
    for override in [
        '''gradle.projectsEvaluated {
    val t = tasks.getByName("kaptTestKotlin") as org.jetbrains.kotlin.gradle.internal.KaptWithoutKotlincTask
    t.javacOptions.put("-Xmaxerrs", "2")
}''',
        'kapt { javacOptions { option("-processorpath", "unlocked.jar") } }',
    ]:
        script.write_text(original + override + "\n")
        bad = subprocess.run([tandoor_bin(), "import"], cwd=root, text=True, capture_output=True, env=env)
        assert bad.returncode and "custom javacOptions" in bad.stderr, (bad.stdout, bad.stderr)
    assert "unlocked.jar" not in model.read_text()
    print("Gradle 9.9.4 kotlin(kapt) import and JVM tests passed", flush=True)


if __name__ == "__main__":
    gradle = find_gradle(os.environ.get("GRADLE") and Path(os.environ["GRADLE"]))
    assert gradle, "Set GRADLE to a Gradle 9.9.4 executable"
    with TemporaryDirectory() as tmp:
        check_import(Path(tmp) / "import", gradle)
        check_build(Path(tmp) / "build")
