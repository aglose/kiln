"""Select from assembled Android classes with Axiomatic 0.14.0, without a device."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from generated_assets import tandoor


def junit_jars(root):
    """Use the same locked JUnit and Hamcrest bytes as the device build."""
    store = Path(os.environ.get("TANDOOR_STORE", Path.home() / ".cache/tandoor"))
    gradle = Path(os.environ.get("GRADLE_USER_HOME", Path.home() / ".gradle"))
    for line in (root / "tandoor.lock").read_text().splitlines():
        if line.startswith(("library junit:junit:", "library org.hamcrest:hamcrest-core:")):
            _, coordinate, name, digest, *_ = line.split()
            cache = gradle.joinpath("caches/modules-2/files-2.1", *coordinate.split(":"))
            candidates = [store / "files" / digest / name, *cache.glob(f"*/{name}")]
            yield next(p for p in candidates if p.is_file() and hashlib.sha256(p.read_bytes()).hexdigest() == digest)


with TemporaryDirectory(prefix="axiom-device-") as directory:
    root = Path(directory).resolve()
    out = root / "build/native-device"
    app = root / "app"
    shared = app / "src/main/java/demo/Shared.java"
    suite = app / "src/androidTest/java/demo/Suite.java"
    for source in (shared, suite):
        source.parent.mkdir(parents=True)
    (root / "tandoor.xdl").write_text("""project {
  name "device-selection"
  tools { kotlin "2.3.0", androidBuildTools "36.0.0" }
  defaults [Module { java 11 }, Android { compileSdk 36, minSdk 24 }]
}
""")
    (app / "tandoor.xdl").write_text("""androidApplication {
  namespace "demo.app"
  applicationId "demo.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  testing { device { runner "android.app.Instrumentation" } }
  testDependencies { device { implementation ["junit:junit:4.13.2"] } }
}
""")
    (app / "src/main/AndroidManifest.xml").write_text("<manifest><application/></manifest>")
    shared.write_text("""package demo;
public class Shared {
    public static int value() { return 1; }
    public static int other() { return 2; }
}
""")
    suite.write_text("""package demo;
public class Suite {
    @org.junit.Test public void changed() { org.junit.Assert.assertEquals(1, Shared.value()); }
    @org.junit.Test public void stable() { org.junit.Assert.assertEquals(2, Shared.other()); }
}
""")

    def assemble(*flags):
        report = tandoor(root, "device-test", ":app", "--assemble-only", "--once", *flags,
                         env=dict(os.environ, TANDOOR_OUT=str(out)))
        return Path(report["apk"]).read_bytes(), Path(report["testApk"]).read_bytes()

    def run(*command):
        subprocess.run(command, cwd=root, check=True, timeout=60)

    def selected(name):
        run("axiom", "select", "--repo", ".", "--target", "android",
            "--golden", "golden.axg", "--out", name)
        return (root / name).read_text().splitlines()

    original, _ = assemble()
    # Record the pure Java tests on the host using the actual pre-dex class files.
    jars = Path(os.environ["AXIOM_HOME"]) / "libexec"
    classes = [out / "debug/app/javac", out / "debug/app@androidTest/javac"]
    classpath = os.pathsep.join(map(str, [*classes, *junit_jars(root)]))
    (root / "witness").mkdir()
    run("java", f"-javaagent:{jars}/axiom-agent-all.jar=boot={jars}/axiom-boot.jar,"
        "out=witness/tests.jsonl,packages=demo,isolation=jvm,env=android",
        "-cp", classpath, "org.junit.runner.JUnitCore", "demo.Suite")
    witnesses = [json.loads(line) for line in (root / "witness/tests.jsonl").read_text().splitlines()]
    assert sorted(w["test"] for w in witnesses) == ["demo.Suite#changed", "demo.Suite#stable"]
    assert all(w["passed"] and w["sealed"] for w in witnesses), witnesses
    run("axiom", "snapshot", "--repo", ".", "--target", "android",
        "--witness-dir", "witness", "--out", "golden.axg")
    assert selected("unchanged.txt") == []
    shared.write_text(shared.read_text().replace("return 1;", "return 3;"))
    edited = assemble("--locked", "--offline")
    assert edited[0] != original
    assert selected("edited.txt") == ["demo.Suite#changed"]
    shutil.rmtree(out)
    assert assemble("--locked", "--offline") == edited
    assert selected("clean.txt") == ["demo.Suite#changed"]
