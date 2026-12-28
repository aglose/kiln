"""Strict compilation with Maven transitives, explicit API exports and Android packaging."""
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from aidl_apt import tandoor, sha256
from kapt import write


def repository(root):
    names = ["Bridge", "Hidden", "Unused", "Exported", "Facade", "ProjectApi", "CompileApi", "PrivateImpl"]
    src = [write(root, f"src/{name}.java", f"""package example;
public class {name} {{ public static int number() {{ return 1; }} }}
""") for name in names]
    subprocess.run(["javac", "--release", "17", "-proc:none", "-d", str(root / "classes"), *src], check=True)
    for name in names:
        folder = root / "repo/example" / name / "1"
        artifact = name + "-1.jar"
        extra = ""
        if name == "Bridge":
            deps = "".join(f"<dependency><groupId>example</groupId><artifactId>{dep}</artifactId>"
                           f"<version>1</version></dependency>" for dep in ("Hidden", "Unused"))
            extra = f"<dependencies>{deps}</dependencies>"
        if name == "Facade":
            extra = "<!-- do_not_remove: published-with-gradle-metadata -->"
            variants = [{
                "name": usage + "Elements",
                "attributes": {"org.gradle.usage": "java-" + usage, "org.gradle.category": "library"},
                "files": [{"name": artifact, "url": artifact}],
                "dependencies": [{"group": "example", "module": "Exported", "version": {"requires": "1"}}],
            } for usage in ("api", "runtime")]
            write(folder, f"{name}-1.module", json.dumps({"formatVersion": "1.1", "variants": variants}))
        write(folder, f"{name}-1.pom", f"""<project><modelVersion>4.0.0</modelVersion>
<groupId>example</groupId><artifactId>{name}</artifactId><version>1</version>{extra}</project>""")
        with ZipFile(folder / artifact, "w") as jar:
            file = f"example/{name}.class"
            jar.writestr(file, (root / "classes" / file).read_bytes())


def lists(root):
    result = {}
    values = []
    for line in (root / "tandoor.lock").read_text().splitlines():
        if line.startswith("["):
            values = result[line] = []
        elif line:
            values.append(line)
    return result


def snapshots(root):
    state = json.loads((root / ".tandoor/debug/state.json").read_text())
    return len(state["steps"][":app kotlin"]["compiled"])


def check(root):
    repository(root)
    write(root, "tandoor.xdl", f"""project {{
  name "strict"
  tools {{ kotlin "2.3.0" }}
  repositories [{{ url "{(root / 'repo').as_uri()}", only ["example"], exclusive true }}, :google, :mavenCentral]
}}""")
    write(root, "shared/tandoor.xdl", """jvmLibrary {
  dependencies {
    api ["example:ProjectApi:1"]
    compileOnlyApi ["example:CompileApi:1"]
    implementation ["example:PrivateImpl:1"]
  }
}""")
    for name in ("left", "right"):
        write(root, f"{name}/tandoor.xdl", "jvmLibrary { dependencies { api [:projects.shared] } }")
    config = write(root, "app/tandoor.xdl", """androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  compileSdk 36
  targetSdk 36
  minSdk 24
  versionCode 1
  versionName "1.0"
  dependencies {
    implementation [:projects.left, :projects.right, "example:Bridge:1", "example:Facade:1"]
  }
}""")
    write(root, "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
    source = write(root, "app/src/main/kotlin/Consumer.kt", """package sample.app
import example.*
fun read() = Bridge.number() + Exported.number() + ProjectApi.number()
""")
    java = write(root, "app/src/main/java/Reader.java", """package sample.app;
public class Reader { int read() { return example.Bridge.number(); } }
""")
    args = ("build", ":app", "--once")
    offline = (*args, "--offline", "--locked")
    first = sha256(root / tandoor(root, *args)["apk"])
    baseline = lists(root)
    before = snapshots(root)
    full = baseline["[compile :app debug]"]
    assert "[strictCompile :app debug]" not in baseline
    assert "example:PrivateImpl:1" not in full and full.count(":shared") == 1
    strict = config.read_text().replace("  namespace", "  strictDeps true\n  namespace")
    config.write_text(strict)
    assert "tandoor.lock" in str(tandoor(root, *offline, ok=False))
    assert sha256(root / tandoor(root, *args)["apk"]) == first
    selected = lists(root)
    assert selected["[compile :app debug]"] == full
    assert selected["[runtime :app debug]"] == baseline["[runtime :app debug]"]
    narrowed = selected["[strictCompile :app debug]"]
    for name in ["Bridge", "Facade", "ProjectApi", "CompileApi", "Exported"]:
        assert f"example:{name}:1" in narrowed, narrowed
    assert "example:PrivateImpl:1" in selected["[runtime :app debug]"]
    assert "example:CompileApi:1" not in selected["[runtime :app debug]"]
    omitted = set(full) - set(narrowed)
    assert {"example:Hidden:1", "example:Unused:1"} <= omitted, (full, narrowed)
    assert [entry for entry in full if entry not in omitted] == narrowed
    after = snapshots(root)
    assert before - after == len(omitted), (before, after, omitted)
    jars = lambda entries: sum(entry.startswith("example:") for entry in entries)
    assert (jars(full), jars(narrowed)) == (7, 5)
    print(f"App Kotlin classpath snapshots {before} -> {after}. Fixture JARs {jars(full)} -> {jars(narrowed)}.")
    assert not tandoor(root, *offline)["steps"]

    lock = root / "tandoor.lock"
    text = lock.read_text()
    lock.write_text(text.replace("[strictCompile :app debug]", "[other :app debug]"))
    assert "lacks [strictCompile :app debug]" in str(tandoor(root, *offline, ok=False))
    lock.write_text(text.replace("[strictCompile :app debug]", "[strictCompile :app debug]\nexample:Hidden:1"))
    assert "ordered subset" in str(tandoor(root, *offline, ok=False))
    lock.write_text(text)

    def missing(step):
        report = tandoor(root, *offline, ok=False)
        assert report["failed"][0]["step"] == step, report
        errors = str(report)
        assert all(part in errors for part in ["strictDeps", "example:Hidden:1", "dependencies.implementation"]), errors

    java.write_text(java.read_text().replace("Bridge", "Hidden"))
    missing(":app javac")
    source.write_text(source.read_text().replace("Bridge", "Hidden"))
    missing(":app kotlin")
    config.write_text(strict.replace('"example:Bridge:1"', '"example:Bridge:1", "example:Hidden:1"'))
    restored = sha256(root / tandoor(root, *args)["apk"])
    assert "example:Hidden:1" in lists(root)["[strictCompile :app debug]"]
    source.write_text(source.read_text().replace("read() = ", "read() = 3 + "))
    edited = sha256(root / tandoor(root, *offline)["apk"])
    fresh = tandoor(root, *offline, env={"TANDOOR_OUT": str(root.parent / "clean")})
    assert restored != edited == sha256(root / fresh["apk"])
    print("Strict Kotlin and Java diagnostics, ordered classpaths, runtime and clean APK parity passed.")


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        check(Path(tmp) / "project")
