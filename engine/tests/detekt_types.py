"""Run detekt with and without types. Needs kiln on PATH, JAVA_HOME (17+) and Maven Central for the first lock."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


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
    env = dict(os.environ, KILN_STORE=str(store), GRADLE_USER_HOME=str(folder / "gradle"))

    def kiln(*args, success=True):
        run = subprocess.run(["kiln", *args], cwd=root, env=env, text=True, capture_output=True)
        assert (run.returncode == 0) == success, (args, run.stdout, run.stderr)
        return run

    def style(*modules, success=True):
        run = kiln("check-style", *modules, "--locked", "--offline", "--json", success=success)
        data = json.loads(run.stdout)
        assert data["ok"] == success, data
        return data

    publish(repo, "1", "Safe")
    publish(repo, "2", "Danger")
    write(root / "kiln.xdl", f"""project {{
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
        write(root / name / "kiln.xdl", f"jvmLibrary {{ detekt {{ {cp} }} }}\n")

    source = "fun call(api: sample.Api) = api.action().run()\n"
    for name, version in [("plain", None), ("typed", "1"), ("danger", "2")]:
        module(name, version)
        write(root / name / "src/main/kotlin/Call.kt", source)
    kiln("lock")
    lock = root / "kiln.lock"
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
    missing = kiln("check-style", ":danger", "--locked", "--offline", success=False)
    assert "sample:api:2" in str(missing) and "--offline" in str(missing), missing
    jar.write_bytes(b"broken")
    broken = style(":danger", success=False)
    assert not broken["problems"] and "checksum" in str(broken["failed"]), broken
    jar.write_bytes(saved)
    assert lock.read_bytes() == before

    # Keep the source unchanged. Only the declared class path changes the result.
    module("typed", "2")
    stale = kiln("check-style", ":typed", "--locked", "--offline", success=False)
    assert "does not fit" in str(stale) and lock.read_bytes() == before, stale
    kiln("lock", "--offline")
    after = lock.read_bytes()
    expected.update(module=":typed", file="typed/src/main/kotlin/Call.kt")
    changed = style(":typed", success=False)
    assert changed["problems"] == [expected] and not changed["failed"], changed
    shutil.rmtree(root / ".kiln")
    assert style(":typed", success=False)["problems"] == changed["problems"]
    assert lock.read_bytes() == after and (root / expected["file"]).read_text() == source


with tempfile.TemporaryDirectory() as folder:
    check(Path(folder).resolve())
print("locked offline detekt type resolution: ok")
