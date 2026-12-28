"""An editor's side of `tandoor bsp`, against a project with Android and JVM modules.

Needs tandoor on PATH, JAVA_HOME (17+), ANDROID_HOME with platform 36, and Google's repository and Maven Central for the first lock.
"""
import json
import os
from pathlib import Path
import queue
import shutil
import subprocess
import tempfile
import threading
import urllib.parse
import zipfile

BUILD, TEST = 300, 300


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def file(uri):
    parts = urllib.parse.urlsplit(uri)
    assert parts.scheme == "file" and not parts.netloc, uri
    return Path(urllib.parse.unquote(parts.path))


class Editor:
    """Speaks JSON-RPC to the program that the connection file names, and keeps what it is told."""

    def __init__(self, root, env, *flags):
        connection = json.loads((root / ".bsp/tandoor.json").read_text())
        self.process = subprocess.Popen([*connection["argv"], *flags], cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.messages, self.told, self.number = queue.Queue(), [], 0
        threading.Thread(target=self.listen, daemon=True).start()

    def listen(self):
        # Anything but whole messages on standard output breaks an editor, so it breaks this test.
        out = self.process.stdout
        try:
            while header := out.readline():
                name, length = header.decode("ascii").split(":")
                assert name == "Content-Length" and out.readline() == b"\r\n", header
                message = json.loads(out.read(int(length)))
                assert message["jsonrpc"] == "2.0", message
                self.messages.put(message)
        except Exception as error:
            self.messages.put(error)
        self.messages.put(None)

    def raw(self, body):
        self.process.stdin.write(b"Content-Length: %d\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n%s" % (len(body), body))
        self.process.stdin.flush()

    def send(self, method, params=None, request=True):
        message = {"jsonrpc": "2.0", "method": method, "params": params}
        if request:
            self.number += 1
            message["id"] = self.number
        self.raw(json.dumps(message, ensure_ascii=False).encode())
        return self.number

    def answer(self, number, timeout=BUILD):
        """The answer to a request. What comes before it goes to `told`."""
        while True:
            message = self.messages.get(timeout=timeout)
            assert isinstance(message, dict), message
            if "method" not in message:
                assert message["id"] == number, message
                return message
            assert "id" not in message, message
            self.told.append((message["method"], message["params"]))

    def ask(self, method, params=None, error=None):
        self.told = []
        message = self.answer(self.send(method, params))
        if error is not None:
            assert message.get("error", {}).get("code") == error and message["error"]["message"], message
            return message["error"]
        assert "result" in message and "error" not in message, (method, message, self.told)
        return message["result"]

    def heard(self, method, **having):
        return [p for m, p in self.told if m == method and all(p.get(k) == v for k, v in having.items())]

    def diagnostics(self):
        """By file name: what was published last, as (severity, line, character, message)."""
        return {file(p["textDocument"]["uri"]).name: [(d["severity"], *d["range"]["start"].values(), d["message"]) for d in p["diagnostics"]]
                for p in self.heard("build/publishDiagnostics")}

    def end(self, code=0):
        assert self.process.wait(timeout=30) == code, self.process.returncode
        assert self.messages.get(timeout=10) is None


def project(root, repo):
    """`app` uses `ui`, which uses `domain`. No application uses `tool`, which is Java and brings an AAR to nobody."""
    folder = repo / "sample/widget/1"
    java = Path(os.environ["JAVA_HOME"]) / "bin"
    write(folder / "Widget.java", "package sample; public class Widget { public static int size() { return 3; } }\n")
    subprocess.run([java / "javac", "--release", "11", "-d", folder / "classes", folder / "Widget.java"], check=True)
    subprocess.run([java / "jar", "cf", folder / "classes.jar", "-C", folder / "classes", "sample"], check=True)
    with zipfile.ZipFile(folder / "widget-1.aar", "w") as aar:
        aar.writestr("AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="sample.widget"/>\n')
        aar.write(folder / "classes.jar", "classes.jar")
        aar.writestr("R.txt", "")
    write(folder / "widget-1.pom", """<project><modelVersion>4.0.0</modelVersion>
<groupId>sample</groupId><artifactId>widget</artifactId><version>1</version><packaging>aar</packaging></project>
""")
    write(root / "tandoor.xdl", f"""project {{
  name "editor"
  tools {{ kotlin "2.3.0", androidBuildTools "36.0.0" }}
  repositories [{{ url "{repo.as_uri()}", only ["sample"] }}, :google, :mavenCentral]
  defaults [Module {{ java 17 }}, Android {{ compileSdk 36, minSdk 24 }}]
}}
""")
    write(root / "domain/tandoor.xdl", 'jvmLibrary {\n  testDependencies { unit { implementation ["junit:junit:4.13.2"] } }\n}\n')
    write(root / "domain/src/main/kotlin/Price.kt", "package domain\n\nclass Price(val cents: Int) {\n    fun twice() = Price(cents * 2)\n}\n")
    write(root / "domain/src/test/kotlin/PriceTest.kt", """package domain

import org.junit.Assert.assertEquals
import org.junit.Ignore
import org.junit.Test

class PriceTest {
    @Test fun twice() = assertEquals(4, Price(2).twice().cents)
    @Test @Ignore fun later() = Unit
}
""")
    write(root / "ui/tandoor.xdl", """androidLibrary {
  namespace "editor.ui"
  viewBinding { version "9.5.3" }
  dependencies { api [:projects.domain], implementation ["sample:widget:1"] }
}
""")
    write(root / "ui/src/main/res/layout/item.xml", '<TextView xmlns:android="http://schemas.android.com/apk/res/android" '
          'android:id="@+id/item" android:layout_width="wrap_content" android:layout_height="wrap_content"/>\n')
    write(root / "ui/src/main/res/values/strings.xml", '<resources><string name="hello">Hello</string></resources>\n')
    write(root / "ui/src/main/kotlin/Item.kt", """package editor.ui

import domain.Price

fun hello(): Int = R.string.hello + sample.Widget.size()
fun show(price: Price): Int = price.twice().cents
""")
    write(root / "app/tandoor.xdl", """androidApplication {
  namespace "editor"
  applicationId "editor.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  buildConfig [:]
  dependencies { implementation [:projects.ui] }
}
""")
    write(root / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>\n")
    write(root / "app/src/main/kotlin/App.kt", "package editor\n\nfun app(): Int = if (BuildConfig.DEBUG) editor.ui.show(domain.Price(1)) else 0\n")
    write(root / "tool/tandoor.xdl", 'jvmLibrary { dependencies { implementation ["org.apache.commons:commons-lang3:3.17.0"] } }\n')
    write(root / "tool/src/main/java/Tool.java", "public class Tool { String name = org.apache.commons.lang3.StringUtils.upperCase(\"a\"); }\n")
    write(root / "tool/src/main/resources/tool.txt", "tool\n")


def check(folder):
    root, repo = folder / "editor project", folder / "repo"
    env = dict(os.environ, TANDOOR_STORE=str(folder / "store"), GRADLE_USER_HOME=str(folder / "gradle"))
    project(root, repo)

    def tandoor(*args, success=True):
        run = subprocess.run(["tandoor", *args], cwd=root, env=env, text=True, capture_output=True)
        assert (run.returncode == 0) == success, (args, run.stdout, run.stderr)
        return run.stdout + run.stderr

    # The connection file, from any folder of the project.
    connection = root / ".bsp/tandoor.json"
    subprocess.run(["tandoor", "bsp", "install"], cwd=root / "ui", env=env, check=True, capture_output=True)
    data = json.loads(connection.read_text())
    program = shutil.which("tandoor")
    assert Path(data["argv"][0]).is_absolute() and os.path.samefile(data["argv"][0], program), data
    assert data["argv"][1:] == ["bsp"] and data["name"] == "tandoor" and data["version"], data
    assert data["bspVersion"] == "2.1.0" and data["languages"] == ["kotlin", "java"], data
    tandoor("bsp", "install", "--output", str(folder / "other/k.json"), "--variant", "release", "--locked")
    assert json.loads((folder / "other/k.json").read_text())["argv"][1:] == ["bsp", "--variant", "release", "--locked"]
    assert "no variant nothing" in tandoor("bsp", "install", "--variant", "nothing", success=False)
    assert "--output is for" in tandoor("build", "--output", "x", success=False)

    editor = Editor(root, env)
    # Nothing works before the greeting, and nonsense gets an answer instead of the end of the server.
    editor.ask("workspace/buildTargets", error=-32002)
    hello = editor.ask("build/initialize", {"displayName": "test", "version": "1", "bspVersion": "2.1.0", "rootUri": root.as_uri(),
                                            "capabilities": {"languageIds": ["kotlin", "java"]}})
    assert hello["displayName"] == "tandoor" and hello["bspVersion"] == "2.1.0", hello
    able = hello["capabilities"]
    assert able["compileProvider"] == able["testProvider"] == {"languageIds": ["kotlin", "java"]}, able
    assert all(able[k] for k in ("inverseSourcesProvider", "dependencySourcesProvider", "dependencyModulesProvider", "resourcesProvider", "canReload")), able
    editor.send("build/initialized", {}, request=False)
    editor.send("$/unknown", {}, request=False)
    editor.raw(b"{nonsense")
    assert editor.answer(None)["error"]["code"] == -32700
    editor.ask("buildTarget/unknown", {}, error=-32601)
    editor.ask("build/initialize", {}, error=-32600)

    # Every module and its tests, with what each uses. This also writes the lock.
    targets = {t["displayName"]: t for t in editor.ask("workspace/buildTargets")["targets"]}
    assert sorted(targets) == [":app", ":domain", ":domain@test", ":tool", ":ui"], sorted(targets)
    ids = {name: t["id"] for name, t in targets.items()}
    names = {t["uri"]: name for name, t in ids.items()}
    assert len(names) == 5
    assert {n: t["tags"] for n, t in targets.items()} == {":app": ["application"], ":domain": ["library"], ":domain@test": ["test"], ":tool": ["library"], ":ui": ["library"]}
    assert {n: [names[d["uri"]] for d in t["dependencies"]] for n, t in targets.items()} == {
        ":app": [":ui"], ":domain": [], ":domain@test": [":domain"], ":tool": [], ":ui": [":domain"]}
    for name, target in targets.items():
        assert file(target["baseDirectory"]) == root / name[1:].split("@")[0], target
        assert target["languageIds"] == ["kotlin", "java"] and target["dataKind"] == "jvm" and target["data"]["javaVersion"] == "17", target
        assert (file(target["data"]["javaHome"]) / "bin/java").is_file(), target
        assert target["capabilities"]["canCompile"] and target["capabilities"]["canTest"] == ("@test" in name), target
    lock = (root / "tandoor.lock").read_bytes()
    assert b"[compile :tool]" in lock and b"[compile :domain@test]" in lock

    def items(method, *of):
        got = editor.ask(f"buildTarget/{method}", {"targets": [ids[n] for n in of]})["items"]
        assert [names[i["target"]["uri"]] for i in got] == list(of), got
        return {names[i["target"]["uri"]]: i for i in got}

    every = sorted(ids)
    out = root / ".tandoor/debug"
    found = {n: {(str(file(s["uri"]).relative_to(root)), s["generated"]) for s in i["sources"]} for n, i in items("sources", *every).items()}
    assert found == {
        ":app": {("app/src/main/kotlin", False), (".tandoor/debug/app/generated/java", True)},
        ":domain": {("domain/src/main/kotlin", False)}, ":domain@test": {("domain/src/test/kotlin", False)},
        ":tool": {("tool/src/main/java", False)},
        ":ui": {("ui/src/main/kotlin", False), (".tandoor/debug/ui/generated/binding", True)}}, found
    assert all(s["kind"] == 2 and s["uri"].endswith("/") for s in items("sources", ":ui")[":ui"]["sources"])
    found = {n: [str(file(r).relative_to(root)) for r in i["resources"]] for n, i in items("resources", *every).items()}
    assert found == {":app": [], ":domain": [], ":domain@test": [], ":tool": ["tool/src/main/resources"], ":ui": ["ui/src/main/res"]}, found

    # Libraries as the lock names them, all of them on this machine.
    locked = {(f, digest) for _, _, f, digest, *_ in (line.split() for line in lock.decode().splitlines() if line.startswith("library "))}
    found = {n: [file(s) for s in i["sources"]] for n, i in items("dependencySources", *every).items()}
    assert all(f.is_file() and (f.name, f.parent.name) in locked for files in found.values() for f in files), found
    has = {n: {f.name for f in files} for n, files in found.items()}
    assert "widget-1.aar" in has[":ui"] and "commons-lang3-3.17.0.jar" in has[":tool"] and "junit-4.13.2.jar" in has[":domain@test"], has
    assert "junit-4.13.2.jar" not in has[":domain"] and "commons-lang3-3.17.0.jar" not in has[":app"], has
    modules = {m["name"]: m for m in items("dependencyModules", ":ui")[":ui"]["modules"]}
    widget = modules["sample:widget"]
    assert widget["version"] == "1" and widget["dataKind"] == "maven" and widget["data"]["organization"] == "sample", widget
    assert [file(a["uri"]).suffix for a in widget["data"]["artifacts"]] == [".aar", ".jar"], widget
    assert "org.jetbrains.kotlin:kotlin-stdlib" in modules

    def paths(name):
        item = items("javacOptions", name)[name]
        assert item["options"][:4] == ["-source", "17", "-target", "17"], item
        return [file(c) for c in item["classpath"]], file(item["classDirectory"])

    before, classes = paths(":ui")
    assert classes == out / "ui/javac"
    assert before[0].name == "android.jar" and {out / "domain/kotlin", out / "ui/R.jar"} <= set(before), before
    assert [f for f in before if not f.is_relative_to(out) and not f.exists()] == []
    assert any(f.name == "classes.jar" for f in before) and not any(f.suffix == ".aar" for f in before), before
    before = paths(":tool")[0]
    assert "commons-lang3-3.17.0.jar" in {f.name for f in before} and "android.jar" not in {f.name for f in before}, before

    def owner(path):
        return sorted(names[t["uri"]] for t in editor.ask("buildTarget/inverseSources", {"textDocument": {"uri": path.as_uri()}})["targets"])

    item = root / "ui/src/main/kotlin/Item.kt"
    assert owner(item) == [":ui"] and owner(root / "domain/src/test/kotlin/New.kt") == [":domain@test"] and owner(root / "tandoor.xdl") == []

    # Compile everything. Then the class path is there, too.
    def compile(*of, status=1, origin="o"):
        result = editor.ask("buildTarget/compile", {"targets": [ids[n] for n in of], "originId": origin})
        assert result == {"statusCode": status, "originId": origin}, (result, editor.told)
        started = [names[p["data"]["target"]["uri"]] for p in editor.heard("build/taskStart", dataKind="compile-task")]
        done = {names[p["data"]["target"]["uri"]]: p for p in editor.heard("build/taskFinish", dataKind="compile-report")}
        assert started == list(of) and sorted(done) == sorted(of), editor.told
        return {n: (p["status"], p["data"]["errors"]) for n, p in done.items()}

    assert compile(*every) == {n: (1, 0) for n in every} and editor.diagnostics() == {}, editor.told
    for made in ("ui/kotlin/editor/ui/ItemKt.class", "app/generated/java/editor/BuildConfig.java", "tool/javac/Tool.class",
                 "domain@test/kotlin/domain/PriceTest.class", "ui/generated/binding/editor/ui/databinding/ItemBinding.java"):
        assert (out / made).is_file(), made
    assert not list(out.rglob("*.apk"))
    after = paths(":ui")[0]
    assert all(f.exists() for f in after if f != out / "ui/kotlin"), after

    # An error stands where it is, in the module that has it. A module that only uses it fails with it, others do not.
    price = root / "domain/src/main/kotlin/Price.kt"
    good = price.read_text()
    price.write_text(good.replace("Price(cents * 2)", "Missing(cents * 2)"))
    done = compile(":app", ":tool", status=2)
    assert done[":tool"] == (1, 0) and done[":app"][0] == 2 and done[":app"][1] == 1, done
    [said] = editor.heard("build/publishDiagnostics")
    assert file(said["textDocument"]["uri"]) == price and names[said["buildTarget"]["uri"]] == ":domain" and said["reset"] and said["originId"] == "o", said
    [problem] = said["diagnostics"]
    assert problem["range"] == {"start": {"line": 3, "character": 18}, "end": {"line": 3, "character": 25}}, problem
    assert problem["severity"] == 1 and "Missing" in problem["message"], problem
    # The same again, then corrected: the editor is told that nothing is left.
    compile(":domain", status=2)
    assert len(editor.diagnostics()["Price.kt"]) == 1
    price.write_text(good)
    compile(":app")
    assert editor.diagnostics() == {"Price.kt": []}, editor.told
    compile(":app")
    assert editor.diagnostics() == {}, editor.told
    # Java has errors, too, and Kotlin has warnings, which stay as long as the file does.
    tool = root / "tool/src/main/java/Tool.java"
    java = tool.read_text()
    tool.write_text("public class Tool {\n    int name = missing;\n}\n")
    warned = item.read_text() + "@Deprecated(\"no\") fun old() = 1\nfun use() = old()\n"
    item.write_text(warned)
    done = compile(":tool", ":ui", status=2)
    said = editor.diagnostics()
    assert said["Tool.java"][0][:2] == (1, 1) and [d[:3] for d in said["Item.kt"]] == [(2, 7, 12)], said
    assert done == {":tool": (2, 1), ":ui": (1, 0)}, done
    tool.write_text(java)
    compile(":tool", ":ui")
    assert editor.diagnostics() == {"Tool.java": []}, editor.told

    # Tests: each one is told, a failure has its place, and one that does not compile is no success.
    def test(*arguments, status=1):
        result = editor.ask("buildTarget/test", {"targets": [ids[":domain@test"]], "originId": "t", "arguments": list(arguments)})
        assert result == {"statusCode": status, "originId": "t"}, (result, editor.told)
        [report] = editor.heard("build/taskFinish", dataKind="test-report")
        cases = {p["data"]["displayName"]: p["data"] for p in editor.heard("build/taskFinish", dataKind="test-finish")}
        assert report["status"] == status and names[report["data"]["target"]["uri"]] == ":domain@test", report
        return tuple(report["data"][k] for k in ("passed", "failed", "ignored")), cases

    count, cases = test()
    assert count == (1, 0, 1) and {n: c["status"] for n, c in cases.items()} == {"domain.PriceTest.twice": 1, "domain.PriceTest.later": 3}, cases
    assert test("--only", "PriceTest.twice")[0] == (1, 0, 0)
    nothing = {"targets": [ids[":domain@test"]], "arguments": ["--only", "Nothing"]}
    assert editor.ask("buildTarget/test", nothing) == {"statusCode": 2}, "a name that no test has is no success"
    tests = root / "domain/src/test/kotlin/PriceTest.kt"
    fine = tests.read_text()
    tests.write_text(fine.replace("assertEquals(4", "assertEquals(5"))
    count, cases = test(status=2)
    broken = cases["domain.PriceTest.twice"]
    assert count == (0, 1, 1) and broken["status"] == 2 and "expected:<5>" in broken["message"], cases
    assert file(broken["location"]["uri"]) == tests and broken["location"]["range"]["start"]["line"] == 7, broken
    tests.write_text(fine.replace("Price(2)", "Prize(2)"))
    assert test(status=2)[0] == (0, 0, 0)
    assert editor.diagnostics()["PriceTest.kt"][0][:2] == (1, 7), editor.told
    tests.write_text(fine)
    assert test()[0] == (1, 0, 1) and editor.diagnostics() == {"PriceTest.kt": []}, editor.told
    editor.ask("buildTarget/test", {"targets": [ids[":domain"]]}, error=-32602)
    editor.ask("buildTarget/test", {"targets": [ids[":domain@test"]], "arguments": ["--nonsense"]}, error=-32602)
    editor.ask("buildTarget/compile", {"targets": [{"uri": "file:///nowhere"}]}, error=-32602)
    editor.ask("buildTarget/sources", {}, error=-32602)

    # A broken build file is said where it is broken, and the project stays as it was known.
    settings = root / "tool/tandoor.xdl"
    text = settings.read_text()
    settings.write_text(text.replace("jvmLibrary {", "jvmLibrary {\n  nonsense 1\n"))
    error = editor.ask("workspace/reload", error=-32603)
    assert "tool/tandoor.xdl:2:3" in error["message"], error
    assert editor.diagnostics()["tandoor.xdl"][0][:3] == (1, 1, 2), editor.told
    assert editor.ask("buildTarget/compile", {"targets": [ids[":tool"]]})["statusCode"] == 2
    assert len(editor.ask("workspace/buildTargets")["targets"]) == 5
    # A new module and a new library are there after a reload.
    settings.write_text(text)
    write(root / "extra/tandoor.xdl", "jvmLibrary { dependencies { api [:projects.tool] } }\n")
    write(root / "extra/src/main/kotlin/Extra.kt", "class Extra : Tool()\n")
    assert editor.ask("workspace/reload") is None
    assert editor.diagnostics() == {"tandoor.xdl": []}, editor.told
    [change] = editor.heard("buildTarget/didChange")
    assert [c["kind"] for c in change["changes"]] == [1], change
    targets = {t["displayName"]: t for t in editor.ask("workspace/buildTargets")["targets"]}
    ids[":extra"] = targets[":extra"]["id"]
    names[ids[":extra"]["uri"]] = ":extra"
    assert targets[":extra"]["dependencies"] == [ids[":tool"]] and b"[compile :extra]" in (root / "tandoor.lock").read_bytes()
    assert compile(":extra") == {":extra": (1, 0)}

    # A request that waits can be taken back.
    editor.told = []
    first = editor.send("buildTarget/compile", {"targets": [ids[":app"]]})
    second = editor.send("buildTarget/compile", {"targets": [ids[":app"]]})
    editor.send("$/cancelRequest", {"id": second}, request=False)
    assert editor.answer(first)["result"]["statusCode"] == 1
    # Whether the word comes in time is up to the machine; either way there is one answer.
    late = editor.answer(second)
    assert late.get("error", {}).get("code") == -32800 or late["result"]["statusCode"] == 1, late

    assert editor.ask("build/shutdown") is None
    editor.ask("workspace/buildTargets", error=-32600)
    editor.send("build/exit", request=False)
    editor.end()

    # What the editor compiled the command line need not compile again, and with --locked nothing changes the lock.
    built = json.loads(tandoor("build", "--once", "--locked", "--offline", "--json"))
    assert built["ok"] and not [s["step"] for s in built["steps"] if s["step"].endswith((" kotlin", " javac"))], built["steps"]
    lock = (root / "tandoor.lock").read_bytes()
    write(root / "extra/tandoor.xdl", 'jvmLibrary { dependencies { api [:projects.tool, "commons-io:commons-io:2.16.1"] } }\n')
    editor = Editor(root, env, "--locked", "--offline")
    editor.ask("build/initialize", {})
    assert "does not fit" in editor.ask("workspace/buildTargets", error=-32603)["message"]
    # An exit without a shutdown is an accident.
    editor.send("build/exit", request=False)
    editor.end(code=1)
    assert (root / "tandoor.lock").read_bytes() == lock


with tempfile.TemporaryDirectory() as folder:
    check(Path(folder).resolve())
print("Build Server Protocol over stdio: ok")
