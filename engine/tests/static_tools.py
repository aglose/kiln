"""Verify ktlint, detekt and `metadataRules` in a small project.

Needs `tandoor` on PATH, JAVA_HOME (JDK 21), ANDROID_HOME, and Maven Central for the first lock. Everything after a lock runs with
--locked --offline. With `--gradle FILE`, that Gradle resolves the same libraries with the same rules, and must agree.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

# A clean build to compare with must not come from the action cache.
os.environ.setdefault("TANDOOR_CACHE", "off")

options = argparse.ArgumentParser(description=__doc__)
options.add_argument("--gradle", help="also compare the metadata rules with this Gradle")
options = options.parse_args()
java = Path(os.environ["JAVA_HOME"]) / "bin"
FIXED = ("--locked", "--offline")


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def tandoor(root, *args, success=True, env=None):
    result = subprocess.run(["tandoor", *args], cwd=root, env=env or environment, text=True, capture_output=True)
    assert (result.returncode == 0) == success, (args, result.stdout, result.stderr)
    return result


def style(root, *args, success=True, env=None):
    """What `check-style` says, without network and with the lock as it is."""
    command = args if args[:1] == ("format",) else ("check-style", *args)
    result = tandoor(root, *command, "--json", *FIXED, success=success, env=env)
    data = json.loads(result.stdout)
    assert data["ok"] == success, data
    data["ran"] = sorted(s["step"] for s in data["steps"])
    data["rules"] = sorted((p["module"], p["tool"], p["file"], p["line"], p["rule"]) for p in data["problems"])
    return data


def lists(root):
    """The lists of tandoor.lock and the checksums of the libraries."""
    found, files, current = {}, {}, None
    for line in (root / "tandoor.lock").read_text().splitlines():
        if line.startswith("["):
            current = found.setdefault(line[1:-1], [])
        elif line.startswith("library "):
            name, file, checksum = line.split()[1:4]
            files.setdefault(name, []).append((file, checksum))
        elif line and current is not None:
            current.append(line)
    return found, files


def check_tools(root):
    write(root / "tandoor.xdl", """project {
  name "style"
  tools { kotlin "2.3.0" }
  defaults [
    Module { java 17 },
    Ktlint { version "1.7.1", ruleSets ["io.nlopez.compose.rules:ktlint:0.4.27"], exclude ["**/generated/**"] },
    Detekt { version "1.23.8", plugins ["io.gitlab.arturbosch.detekt:detekt-formatting:1.23.8"], config ["config/detekt.yml"] },
  ]
}
""")
    write(root / "config/detekt.yml", "style:\n  MagicNumber:\n    active: true\nformatting:\n  NoTabs:\n    active: true\n")
    write(root / ".editorconfig", "root = true\n[*.{kt,kts}]\nktlint_code_style = ktlint_official\n")
    module = "jvmLibrary {\n  ktlint {}\n%s}\n"
    write(root / "one/tandoor.xdl", module % '  detekt { baseline "detekt-baseline.xml" }\n')
    write(root / "two/tandoor.xdl", module % "")
    write(root / "one/detekt-baseline.xml", "<SmellBaseline><ManuallySuppressedIssues/><CurrentIssues>"
          "<ID>MagicNumber:Known.kt$42</ID></CurrentIssues></SmellBaseline>\n")
    one, two = root / "one/src/main/kotlin/one", root / "two/src/main/kotlin/two"
    write(one / "Known.kt", "package one\n\nfun known(n: Int): Int = n + 42\n")
    write(one / "Added.kt", "package one\n\nfun added(n: Int): Int = n + 1\n")
    write(two / "Clean.kt", "package two\n\nfun clean(): Int = 2\n")
    write(two / "generated/Made.kt", "package two.generated\nfun   made( ) = 3")
    tandoor(root, "lock")

    # The lock names every file of the tools with its checksum.
    found, files = lists(root)
    tools = {name.split()[1]: parts for name, parts in found.items() if name.startswith(("tool ktlint-", "tool detekt-"))}
    assert len(tools) == 3 and all(tools.values()), found.keys()
    for wanted in ("com.pinterest.ktlint:ktlint-cli:1.7.1", "io.nlopez.compose.rules:ktlint:0.4.27",
                   "io.gitlab.arturbosch.detekt:detekt-cli:1.23.8", "io.gitlab.arturbosch.detekt:detekt-formatting:1.23.8"):
        assert any(wanted in parts for parts in tools.values()), wanted
    for part in {p for parts in tools.values() for p in parts}:
        assert files[part] and all(len(checksum) == 64 for _, checksum in files[part]), part
    lock = (root / "tandoor.lock").read_bytes()

    # Clean sources: every step runs once, then none.
    every = [":one detekt", ":one ktlint", ":two ktlint"]
    assert style(root)["ran"] == every
    data = style(root)
    assert data["ran"] == [] and data["planned"] == 3, data
    for path in (one / "Added.kt", root / "config/detekt.yml"):
        path.touch()
    assert style(root)["ran"] == []

    # ktlint: fails, says the same again, is corrected, passes, and is not run again.
    bad = "package two\n\nfun clean( ):Int  =   2\n"
    write(two / "Clean.kt", bad)
    first = style(root, success=False)
    assert first["ran"] == [":two ktlint"] and first["rules"], first
    assert {(p["tool"], p["file"]) for p in first["problems"]} == {("ktlint", "two/src/main/kotlin/two/Clean.kt")}
    again = style(root, success=False)
    assert again["problems"] == first["problems"] and again["ran"] == first["ran"], again
    assert (two / "Clean.kt").read_text() == bad, "a check changed the sources"
    text = tandoor(root, "check-style", *FIXED, success=False)
    assert "two/src/main/kotlin/two/Clean.kt:3:" in text.stdout + text.stderr
    fixed = style(root, "--fix")
    assert fixed["formatted"] == ["two/src/main/kotlin/two/Clean.kt"], fixed
    assert (two / "Clean.kt").read_text() == "package two\n\nfun clean(): Int = 2\n"
    assert style(root)["ran"] == []
    # `format` is the same without detekt, and fails on what nobody can correct for you.
    write(two / "Clean.kt", bad + "\nfun Wrong_name() = 1\n")
    data = style(root, "format", ":two", success=False)
    assert data["formatted"] and [r[4] for r in data["rules"]] == ["standard:function-naming"], data
    write(two / "Clean.kt", bad)
    assert style(root, "format")["formatted"] and style(root)["ran"] == []

    # detekt: the baseline covers what is known, not what is new.
    write(one / "Added.kt", "package one\n\nfun added(n: Int): Int = n + 17\n")
    data = style(root, success=False)
    assert data["ran"] == [":one detekt", ":one ktlint"], data
    assert data["rules"] == [(":one", "detekt", "one/src/main/kotlin/one/Added.kt", 3, "MagicNumber")], data
    data = style(root, success=False)
    assert data["ran"] == [":one detekt"] and len(data["rules"]) == 1, data
    write(one / "Added.kt", "package one\n\nfun added(n: Int): Int = n + 1\n")
    assert style(root)["ran"] == [":one detekt", ":one ktlint"]
    assert style(root)["ran"] == []

    # Settings count like sources, each for the tool that reads it.
    def edited(path, old, new, *expect):
        """The rules that find something after an edit; undone, all is well again."""
        before = path.read_text()
        assert old in before
        path.write_text(before.replace(old, new))
        data = style(root, success=not expect)
        path.write_text(before)
        ran = data["ran"]
        assert [r[4] for r in data["rules"]] == list(expect), data
        # What passed is known, and so is only what passed last.
        assert set(style(root)["ran"]) == set(ran)
        assert style(root)["ran"] == []
        return ran

    known = "<ID>MagicNumber:Known.kt$42</ID>"
    assert edited(root / "one/detekt-baseline.xml", known, "", "MagicNumber") == [":one detekt"]
    config = root / "config/detekt.yml"
    assert edited(config, "active: true\nformatting", "active: false\nformatting") == [":one detekt"]
    assert edited(config, "active: true\nformatting", "active: true\n    ignoreNumbers: ['1']\nformatting") == [":one detekt"]
    limit = "ktlint_official\nmax_line_length = 15\n"
    ran = edited(root / ".editorconfig", "ktlint_official\n", limit + "ktlint_standard_function-signature = disabled\n"
                 "ktlint_standard_function-expression-body = disabled\nktlint_standard_binary-expression-wrapping = disabled\n",
                 *["standard:max-line-length"] * 3)
    # Rules of ktlint run in detekt, too, so its step reads the same file.
    assert ran == every, ran
    write(two / ".editorconfig", "[*]\nindent_size = 2\n")
    assert style(root)["ran"] == [":two ktlint"]
    (two / ".editorconfig").unlink()
    assert style(root)["ran"] == [":two ktlint"]
    write(two / "More.kt", "package two\n\nfun more(): Int = 3\n")
    assert style(root)["ran"] == [":two ktlint"]
    (two / "More.kt").unlink()
    assert style(root)["ran"] == [":two ktlint"]

    # Broken settings and missing files are failures, never a pass.
    good = config.read_text()
    config.write_text(good + "nonsense:\n  - [\n")
    data = style(root, success=False)
    assert [f["step"] for f in data["failed"]] == [":one detekt"] and not data["problems"], data
    config.unlink()
    assert "config/detekt.yml" in str(tandoor(root, "check-style", *FIXED, success=False))
    config.write_text(good)
    assert style(root)["ran"] == [":one detekt"]
    empty = dict(environment, TANDOOR_STORE=str(root.parent / "empty"), GRADLE_USER_HOME=str(root.parent / "empty"))
    write(two / "Clean.kt", bad)
    tandoor(root, "check-style", *FIXED, success=False, env=empty)
    style(root, "--fix")
    # Another version is another lock.
    project = root / "tandoor.xdl"
    before = project.read_text()
    project.write_text(before.replace('Detekt { version "1.23.8"', 'Detekt { version "1.23.7"'))
    assert "does not fit" in str(tandoor(root, "check-style", *FIXED, success=False))
    project.write_text(before)

    # A clean start finds the same, with the same lock.
    shutil.rmtree(root / ".tandoor")
    assert style(root)["ran"] == every
    assert (root / "tandoor.lock").read_bytes() == lock
    (root / "tandoor.lock").unlink()
    tandoor(root, "lock", "--offline")
    assert (root / "tandoor.lock").read_bytes() == lock


def publish(repository, name, dependencies=()):
    """A library with one class, named like it, and a POM."""
    version = "1"
    if ":" in name:
        name, version = name.split(":")
    folder = repository / "sample" / name / version
    source = folder / "source" / f"sample/{name}/{name.capitalize()}.java"
    write(source, f"package sample.{name}; public class {name.capitalize()} {{ public static final int VERSION = {version}; }}")
    subprocess.run([java / "javac", "--release", "11", "-d", folder / "classes", source], check=True)
    subprocess.run([java / "jar", "--create", "--date=2000-01-01T00:00:00Z", "--file", folder / f"{name}-{version}.jar", "-C", folder / "classes", "."], check=True)
    shutil.rmtree(folder / "source")
    shutil.rmtree(folder / "classes")
    needs = "".join(f"<dependency><groupId>sample</groupId><artifactId>{n}</artifactId><version>{v}</version></dependency>"
                    for n, v in dependencies)
    write(folder / f"{name}-{version}.pom", f"<project><modelVersion>4.0.0</modelVersion><groupId>sample</groupId><artifactId>{name}</artifactId>"
          f"<version>{version}</version><dependencies>{needs}</dependencies></project>")


def check_metadata(root):
    # `bridge` was published with a dependency that it does not need, without one that it does need, and beside an older `parts`.
    wrong, right = root / "wrong", root / "right"
    for repository, needs in [(wrong, [("junk", "1"), ("core", "2")]), (right, [("core", "2"), ("needed", "1")])]:
        publish(repository, "bridge", needs)
        for name in ("junk", "needed", "core:1", "core:2", "parts:1", "parts:2"):
            publish(repository, name)
    rules = """
  metadataRules [
    { module "sample:bridge", addDependency ["sample:needed:1"], removeDependency ["sample:junk"] },
    { module "sample:core", alignGroup "sample" },
    { module "sample:parts", alignGroup "sample" },
  ]"""

    def project(name, repository, extra, parts):
        folder = root / name
        write(folder / "tandoor.xdl", f"""project {{
  name "metadata"
  tools {{ kotlin "2.3.0", androidBuildTools "36.0.0" }}
  repositories [{{ url "{repository.as_uri()}" }}, :google, :mavenCentral]{extra}
  defaults [Module {{ java 11 }}, Android {{ compileSdk 36, minSdk 24 }}]
}}
""")
        write(folder / "app/tandoor.xdl", f"""androidApplication {{
  applicationId "test.app"
  namespace "test.app"
  versionCode 1
  versionName "1"
  targetSdk 36
  dependencies {{ implementation ["sample:bridge:1", "sample:parts:{parts}"] }}
}}
""")
        write(folder / "app/src/main/AndroidManifest.xml", "<manifest><application/></manifest>")
        write(folder / "app/src/main/java/App.java", "package test.app; class App { Object needed = new sample.needed.Needed(); }")
        return folder

    def build(folder, *flags, success=True):
        return json.loads(tandoor(folder, "build", "--variant", "debug", "--once", "--json", *flags, success=success).stdout)

    def ours(found):
        return {name: [p for p in parts if p.startswith("sample:")] for name, parts in found.items() if ":app" in name}

    # Without the rules the application does not even compile.
    broken = project("broken", wrong, "", "1")
    assert "needed" in str(build(broken, success=False))
    # With them its lists are those of a project whose libraries were published right, and so is the application.
    ruled, clean = project("ruled", wrong, rules, "1"), project("clean", right, "", "2")
    apks = [Path(build(folder)["apk"]).read_bytes() for folder in (ruled, clean)]
    (with_rules, files), (published_right, right_files) = lists(ruled), lists(clean)
    runtime = ["sample:bridge:1", "sample:parts:2", "sample:core:2", "sample:needed:1"]
    assert ours(with_rules)["runtime :app debug"] == runtime, ours(with_rules)
    # What the lock was made for differs, as the build files do. All that it says about libraries is the same.
    assert with_rules.pop("made for") != published_right.pop("made for")
    assert with_rules == published_right, (with_rules, published_right)
    assert {n: files[n] for n in runtime} == {n: right_files[n] for n in runtime}
    assert apks[0] == apks[1]
    assert "sample:parts:1" in ours(lists(broken)[0])["runtime :app debug"]
    assert not build(ruled, *FIXED)["steps"]
    # The lock depends on nothing but the build files, and changes with the rules.
    lock = (ruled / "tandoor.lock").read_bytes()
    (ruled / "tandoor.lock").unlink()
    tandoor(ruled, "lock", "--variant", "debug")
    assert (ruled / "tandoor.lock").read_bytes() == lock
    text = (ruled / "tandoor.xdl").read_text()
    write(ruled / "tandoor.xdl", text.replace(', removeDependency ["sample:junk"]', ""))
    assert "does not fit" in str(tandoor(ruled, "build", "--variant", "debug", "--once", "--locked", success=False))
    tandoor(ruled, "lock")
    assert "sample:junk:1" in ours(lists(ruled)[0])["runtime :app debug"]

    if options.gradle:
        folder = root / "gradle"
        write(folder / "settings.gradle", "")
        write(folder / "build.gradle", f"""plugins {{ id 'java-library' }}
repositories {{ maven {{ url = '{wrong.as_uri()}' }} }}
abstract class Align implements ComponentMetadataRule {{
  void execute(ComponentMetadataContext c) {{ c.details.belongsTo("sample:platform:${{c.details.id.version}}") }}
}}
dependencies {{
  implementation 'sample:bridge:1'
  implementation 'sample:parts:1'
  components {{
    withModule('sample:bridge') {{ allVariants {{ withDependencies {{ add('sample:needed:1'); removeAll {{ it.name == 'junk' }} }} }} }}
    withModule('sample:core', Align)
    withModule('sample:parts', Align)
  }}
}}
tasks.register('show') {{
  def parts = configurations.runtimeClasspath.incoming.artifacts.resolvedArtifacts.map {{ l -> l.collect {{ it.id.componentIdentifier.displayName }} }}
  doLast {{ println 'RUNTIME ' + parts.get().join(' ') }}
}}
""")
        output = subprocess.check_output([options.gradle, "--no-daemon", "--offline", "-q", "show"], cwd=folder, text=True)
        theirs = next(line for line in output.splitlines() if line.startswith("RUNTIME ")).split()[1:]
        assert theirs == runtime, theirs


with tempfile.TemporaryDirectory() as folder:
    folder = Path(folder).resolve()
    # Nothing of this machine's own caches: what the lock names must be enough.
    environment = dict(os.environ, TANDOOR_STORE=str(folder / "store"), GRADLE_USER_HOME=str(folder / "gradle-home"))
    check_tools(folder / "style project")
    check_metadata(folder / "metadata")
print("ktlint, detekt and metadata rules: ok")
