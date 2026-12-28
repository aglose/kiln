"""Run detekt with and without types, and let it correct. Needs tandoor on PATH, JAVA_HOME (17+), ANDROID_HOME with platform 36,
and Google's repository and Maven Central for the first lock."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def publish(repo, version, result):
    """Only the library knows the type returned by action(). Both versions compile the same client."""
    java = Path(os.environ["JAVA_HOME"]) / "bin"
    folder = repo / "sample/api" / version
    source = folder / "Api.java"
    write(source, f"""package sample;
public class Api {{ public {result} action() {{ return new {result}(); }} }}
""")
    other = folder / f"{result}.java"
    write(other, f"package sample; public class {result} {{ public void run() {{}} }}\n")
    subprocess.run([java / "javac", "--release", "11", "-d", folder, source, other], check=True)
    subprocess.run([java / "jar", "cf", folder / f"api-{version}.jar", "-C", folder, "sample"], check=True)
    write(folder / f"api-{version}.pom", f"""<project><modelVersion>4.0.0</modelVersion>
<groupId>sample</groupId><artifactId>api</artifactId><version>{version}</version></project>
""")


def check(folder):
    root, store, repo = folder / "style project", folder / "store with spaces", folder / "repo"
    env = dict(os.environ, TANDOOR_STORE=str(store), GRADLE_USER_HOME=str(folder / "gradle"))

    def tandoor(*args, success=True):
        run = subprocess.run(["tandoor", *args], cwd=root, env=env, text=True, capture_output=True)
        assert (run.returncode == 0) == success, (args, run.stdout, run.stderr)
        return run

    def style(*modules, success=True):
        run = tandoor("check-style", *modules, "--locked", "--offline", "--json", success=success)
        data = json.loads(run.stdout)
        assert data["ok"] == success, data
        return data

    publish(repo, "1", "Safe")
    publish(repo, "2", "Danger")
    write(root / "tandoor.xdl", f"""project {{
  name "typed"
  tools {{ kotlin "2.3.0" }}
  repositories [{{ url "{repo.as_uri()}", only ["sample"] }}, :mavenCentral]
  defaults [Module {{ java 17 }}, Detekt {{ version "1.23.8", config ["rules.yml"] }}]
}}
""")
    write(root / "rules.yml", """style:
  ForbiddenMethodCall:
    active: true
    methods:
      - value: 'sample.Danger.run'
        reason: 'Use safe() instead.'
""")

    def module(name, version):
        cp = f'classpath ["org.jetbrains.kotlin:kotlin-stdlib:2.0.21", "sample:api:{version}"]' if version else ""
        write(root / name / "tandoor.xdl", f"jvmLibrary {{ detekt {{ {cp} }} }}\n")

    source = "fun call(api: sample.Api) = api.action().run()\n"
    for name, version in [("plain", None), ("typed", "1"), ("danger", "2")]:
        module(name, version)
        write(root / name / "src/main/kotlin/Call.kt", source)
    tandoor("lock")
    lock = root / "tandoor.lock"
    before = lock.read_bytes()
    assert before.count(b"[tool detekt-classpath-") == 2
    # Both the type and the rule depend on the second JAR, which is absent from detekt's own class path.
    expected = dict(module=":danger", tool="detekt", file="danger/src/main/kotlin/Call.kt", line=1, column=42,
                    rule="ForbiddenMethodCall", message="The method `sample.Danger.run` has been forbidden: Use safe() instead.")
    first = style(success=False)
    assert first["planned"] == 3 and len(first["steps"]) == 3 and first["problems"] == [expected] and not first["failed"], first
    again = style(success=False)
    assert [s["step"] for s in again["steps"]] == [":danger detekt"] and again["problems"] == [expected], again

    # A missing or damaged class path must never turn an error into an untyped clean pass.
    line = next(line for line in lock.read_text().splitlines() if line.startswith("library sample:api:2 "))
    _, _, filename, digest, *_ = line.split()
    jar = store / "files" / digest / filename
    saved = jar.read_bytes()
    assert hashlib.sha256(saved).hexdigest() == digest
    jar.unlink()
    missing = tandoor("check-style", ":danger", "--locked", "--offline", success=False)
    assert "sample:api:2" in str(missing) and "--offline" in str(missing), missing
    jar.write_bytes(b"broken")
    broken = style(":danger", success=False)
    assert not broken["problems"] and "checksum" in str(broken["failed"]), broken
    jar.write_bytes(saved)
    assert lock.read_bytes() == before

    # Keep the source unchanged. Only the declared class path changes the result.
    module("typed", "2")
    stale = tandoor("check-style", ":typed", "--locked", "--offline", success=False)
    assert "does not fit" in str(stale) and lock.read_bytes() == before, stale
    tandoor("lock", "--offline")
    after = lock.read_bytes()
    expected.update(module=":typed", file="typed/src/main/kotlin/Call.kt")
    changed = style(":typed", success=False)
    assert changed["problems"] == [expected] and not changed["failed"], changed
    shutil.rmtree(root / ".tandoor")
    assert style(":typed", success=False)["problems"] == changed["problems"]
    assert lock.read_bytes() == after and (root / expected["file"]).read_text() == source


def publish_aar(repo):
    """An Android library with one class, in the `classes.jar` of its AAR."""
    publish(repo, "3", "Widget")
    folder = repo / "sample/widget/1"
    write(folder / "AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="sample.widget"/>\n')
    with zipfile.ZipFile(folder / "widget-1.aar", "w") as aar:
        aar.write(folder / "AndroidManifest.xml", "AndroidManifest.xml")
        aar.write(repo / "sample/api/3/api-3.jar", "classes.jar")
        aar.writestr("R.txt", "")
    write(folder / "widget-1.pom", """<project><modelVersion>4.0.0</modelVersion>
<groupId>sample</groupId><artifactId>widget</artifactId><version>1</version><packaging>aar</packaging></project>
""")


def check_automatic(folder):
    """`typeResolution` takes the class path that the module compiles with, and `autoCorrect` changes sources only when asked."""
    root, repo = folder / "automatic project", folder / "automatic-repo"
    env = dict(os.environ, TANDOOR_STORE=str(folder / "store with spaces"), GRADLE_USER_HOME=str(folder / "gradle"))

    def tandoor(*args, success=True):
        run = subprocess.run(["tandoor", *args], cwd=root, env=env, text=True, capture_output=True)
        assert (run.returncode == 0) == success, (args, run.stdout, run.stderr)
        return run

    def style(*args, success=True):
        run = tandoor(*(args if args[:1] == ("format",) else ("check-style", *args)), "--locked", "--offline", "--json", success=success)
        data = json.loads(run.stdout)
        assert data["ok"] == success and "steps" in data, data
        data["ran"] = sorted(s["step"] for s in data["steps"])
        data["found"] = sorted((p["file"], p["line"], p["rule"], p["message"].split("`")[1]) for p in data["problems"])
        return data

    publish(repo, "2", "Danger")
    publish_aar(repo)
    write(root / "tandoor.xdl", f"""project {{
  name "automatic"
  tools {{ kotlin "2.3.0", androidBuildTools "36.0.0" }}
  repositories [{{ url "{repo.as_uri()}", only ["sample"] }}, :google, :mavenCentral]
  defaults [
    Module {{ java 17 }},
    Android {{ compileSdk 36, minSdk 24 }},
    Detekt {{
      version "1.23.8"
      config ["rules.yml"]
      typeResolution true
      autoCorrect true
      plugins ["io.gitlab.arturbosch.detekt:detekt-formatting:1.23.8"]
    }},
  ]
}}
""")
    write(root / "rules.yml", """style:
  ForbiddenMethodCall:
    active: true
    methods: ['sample.Danger.run', 'sample.Widget.run', 'core.Box.open', 'android.util.Log.d', 'own.BuildConfig.toString']
formatting:
  active: true
  autoCorrect: true
  NoMultipleSpaces:
    active: true
    autoCorrect: true
""")
    write(root / "core/tandoor.xdl", "jvmLibrary {}\n")
    box = root / "core/src/main/kotlin/Box.kt"
    write(box, "package core\n\nclass Box { fun open() = 1 }\n\nclass Shop { fun box() = Box() }\n")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "own"
  applicationId "own"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildConfig [:]
  detekt {}
  dependencies { implementation [:projects.core, "sample:widget:1"] }
}
""")
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>\n")
    call = root / "app/src/main/kotlin/Call.kt"
    write(call, """package own

fun library(api: sample.Api) = api.action().run()

fun module() = core.Shop().box().open()

fun android() = android.util.Log.d("a", "b")

fun generated() = BuildConfig().toString()
""")
    # No application uses this one, and it declares nothing for detekt but the block.
    write(root / "tool/tandoor.xdl", 'jvmLibrary {\n  detekt {}\n  dependencies { implementation ["sample:api:2"] }\n}\n')
    tool = root / "tool/src/main/kotlin/Tool.kt"
    write(tool, "fun call(api: sample.Api) = api.action().run()\n")
    tandoor("lock")
    lock = (root / "tandoor.lock").read_bytes()
    assert b"[tool detekt-classpath-" not in lock and b"[compile :tool]" in lock

    # `lock` gets the libraries. The first run also gets the tools that make the classes, such as aapt2.
    tandoor("check-style", "--locked", success=False)

    # An AAR's classes.jar, another module, android.jar and generated classes; a JAR that only `tool` uses.
    rule = "ForbiddenMethodCall"
    app = [(str(call.relative_to(root)), line, rule, name) for line, name in
           [(3, "sample.Widget.run"), (5, "core.Box.open"), (7, "android.util.Log.d"), (9, "own.BuildConfig.toString")]]
    danger = [("tool/src/main/kotlin/Tool.kt", 1, rule, "sample.Danger.run")]
    first = style(success=False)
    assert first["found"] == sorted(app + danger) and not first["failed"], first
    assert (root / "tandoor.lock").read_bytes() == lock
    # A finding is never remembered as a pass.
    assert style(success=False)["ran"] == [":app detekt", ":tool detekt"]
    # The same sources without types have nothing to find.
    settings = root / "tool/tandoor.xdl"
    typed = settings.read_text()
    settings.write_text(typed.replace("detekt {}", "detekt { typeResolution false }"))
    assert style(":tool")["ran"] == [":tool detekt"]
    settings.write_text(typed)

    # A change in another module counts, also where this module stays as it is.
    write(call, "package own\n\nfun module() = core.Shop().box().open()\n")
    write(box, "package core\n\nclass Other { fun open() = 1 }\n\nclass Shop { fun box() = Other() }\n")
    assert style(":app")["ran"] == [":app detekt"]
    assert style(":app")["ran"] == []
    write(box, "package core\n\nclass Box { fun open() = 1 }\n\nclass Shop { fun box() = Box() }\n")
    assert [f[3] for f in style(":app", success=False)["found"]] == ["core.Box.open"]
    # What does not compile has no types: a failure, never a pass. The other module is still checked.
    write(box, "package core\n\nclass Shop { fun box() = Missing() }\n")
    broken = style(success=False)
    assert [f["step"] for f in broken["failed"]] == [":core kotlin"] and broken["found"] == danger, broken
    assert "core/src/main/kotlin/Box.kt:3" in str(broken["failed"]) and "Missing" in str(broken["failed"]), broken
    write(box, "package core\n\nclass Shop { fun box() = 1 }\n")
    write(call, "package own\n\nfun module() = core.Shop().box()\n")

    # A damaged library is no reason for a pass either.
    line = next(line for line in lock.decode().splitlines() if line.startswith("library sample:api:2 "))
    _, _, filename, digest, *_ = line.split()
    jar = folder / "store with spaces/files" / digest / filename
    saved = jar.read_bytes()
    with zipfile.ZipFile(jar, "a") as damaged:
        damaged.writestr("more.txt", "more")
    assert "checksum" in str(style(":tool", success=False)["failed"])
    jar.write_bytes(saved)

    # Only --fix and `format` write. The check that follows sees the corrected files, and only its result is remembered.
    untidy = "fun  call(api:  sample.Api) = api\n"
    tidy = "fun call(api: sample.Api) = api\n"
    write(tool, untidy)
    found = json.loads(tandoor("check-style", ":tool", "--locked", "--offline", "--json", success=False).stdout)
    assert {p["rule"] for p in found["problems"]} == {"NoMultipleSpaces"} and tool.read_text() == untidy, found
    for command in [("--fix", ":tool"), ("format", ":tool")]:
        # Another name each time: what was checked before is not checked again.
        write(tool, untidy.replace("call", command[0].strip("-")))
        fixed = style(*command)
        assert fixed["formatted"] == ["tool/src/main/kotlin/Tool.kt"] and tool.read_text() == tidy.replace("call", command[0].strip("-")), fixed
        assert fixed["ran"] == [":tool detekt", ":tool detekt format"], fixed
        assert style(":tool")["ran"] == []
        assert style(*command)["ran"] == []
    # What it cannot correct still fails, each time.
    write(tool, "fun  call(api: sample.Api) = api.action().run()\n")
    for formatted in (["tool/src/main/kotlin/Tool.kt"], []):
        data = style("--fix", ":tool", success=False)
        assert data["formatted"] == formatted and data["found"] == danger, data
    # Without `autoCorrect` nothing is corrected.
    settings.write_text(typed.replace("detekt {}", "detekt { autoCorrect false }"))
    write(tool, untidy)
    data = json.loads(tandoor("check-style", ":tool", "--fix", "--locked", "--offline", "--json", success=False).stdout)
    assert not data["formatted"] and data["problems"] and tool.read_text() == untidy, data
    assert "has no `ktlint`" in str(tandoor("format", ":tool", "--locked", "--offline", success=False))


with tempfile.TemporaryDirectory() as folder:
    check(Path(folder).resolve())
    check_automatic(Path(folder).resolve())
print("locked offline detekt type resolution, automatic class paths and corrections: ok")
