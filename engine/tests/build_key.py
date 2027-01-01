"""Check that `tandoor key` changes exactly when the APK can, and that a build reads nothing which the key leaves out.

    python3 -B tests/build_key.py [--no-build] [debug|release|bundle|files]…   the sample below: edits of a variant, a cut-down copy, strace
    python3 -B tests/build_key.py cut PROJECT :app ARGUMENT…     a copy with only the files of the key builds the same APK
    python3 -B tests/build_key.py reads PROJECT :app ARGUMENT…   every path a build asks for, also in vain, against the key

The last one asks more than whether a path is in a list: it puts a file at every place where the build looked in vain, and the
key has to change. It needs strace, so Linux. All need tandoor in PATH, a JDK, the Android SDK, and for the sample clang with
wasm32 support, Rust and, if they are installed, an NDK and CMake. Of other projects it prints kinds of files, not names.
"""
import argparse
import ast
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

EXAMPLE = Path(__file__).resolve().parents[1] / "example"
# What an unpacked project has besides its files.
OUTPUTS = (".tandoor", ".git")
FOLDERS = "folders, which native code notes"
# False for a project that somebody names.
SAMPLE = True


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text if isinstance(text, bytes) else text.encode())
    return path


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def key(root, *args, env=None):
    """The key or None, and all that the command says."""
    r = subprocess.run(["tandoor", "key", *args, "--files", "--json"], cwd=root, env={**os.environ, **(env or {})}, capture_output=True, text=True)
    said = json.loads(r.stdout)
    assert said["ok"] == (r.returncode == 0) == bool(said.get("key")), (r.returncode, r.stdout, r.stderr)
    return said.get("key"), said


def key_with(root, path, args):
    """The key while this file, which no build file could be, is here in a folder of its own."""
    write(path, "nonsense\n")
    try:
        return key(root, *args)[0]
    finally:
        shutil.rmtree(path.parent)
        assert key(root, *args)[0], "the copy was not left as it was"


def moved(a, b):
    """Names of the parts in which two answers differ."""
    x, y = ({p["name"]: p["hash"] for p in said["parts"]} for said in (a, b))
    return sorted(n for n in x.keys() | y.keys() if x.get(n) != y.get(n))


def build(root, *args, env=None):
    r = subprocess.run(["tandoor", "build", *args, "--once", "--locked", "--json"], cwd=root, text=True, capture_output=True,
                       env={**os.environ, "TANDOOR_CACHE": "off", **(env or {})})
    report = json.loads(r.stdout)
    # What a compiler says about somebody else's project does not belong in a log.
    assert r.returncode == 0 and report["ok"], json.dumps(report)[-3000:] + r.stderr[-3000:] if SAMPLE else "the build failed"
    return sha256(root / made(report))


def made(report):
    return report.get("bundle") or report["apk"]


def without_lint(root, args):
    """Lint only decides whether a release may be built at all. The key does not cover what it reads, and says so."""
    file = root / args[0].strip(":").replace(":", "/") / "tandoor.xdl"
    text = file.read_text()
    if re.search(r"^  lint \{", text, re.M):
        text = re.sub(r"^  lint \{", "  lint {\n    checkReleaseBuilds false\n", text, count=1, flags=re.M)
    else:
        text = text.rstrip()[:-1] + "  lint { checkReleaseBuilds false }\n}\n"
    file.write_text(text)


def git(root, *args):
    return subprocess.check_output(["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false", *args], cwd=root, text=True).strip()


def ndk():
    sdk = Path(os.environ["ANDROID_HOME"])
    found = sorted((d for d in (sdk / "ndk").glob("*") if (d / "ndk-build").is_file()), key=lambda d: [int(x) for x in re.findall(r"\d+", d.name)])
    cmake = sdk / "cmake/3.22.1/bin/cmake"
    return found[-1].name if found and cmake.is_file() else None


def keystore(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["keytool", "-genkeypair", "-keystore", path, "-storepass", "android", "-keypass", "android", "-alias", "androiddebugkey",
                    "-dname", "CN=Android Debug,O=Android,C=US", "-keyalg", "RSA", "-keysize", "2048", "-validity", "10000"], check=True, capture_output=True)


def fixture(root, with_native=True):
    """The example with one of every kind of input that needs no other library."""
    shutil.copytree(EXAMPLE, root, ignore=shutil.ignore_patterns(".tandoor"))
    app, native, steps = root / "app", ndk() if with_native else None, None
    keystore(app / "debug.keystore")
    shutil.copy(app / "debug.keystore", root.parent / "first.keystore")
    try:
        with TemporaryDirectory() as temp:
            from steps import tool
            wasm = tool(Path(temp))
            steps = write(app / "tools/copy.wasm", wasm.read_bytes())
    except (ImportError, OSError, subprocess.CalledProcessError) as e:
        print(f"no declared generator: {type(e).__name__}", flush=True)
    text = (app / "tandoor.xdl").read_text().rstrip()[:-1]
    text = text.replace("keepRules [:androidOptimize]", 'keepRules [:androidOptimize, "rules.pro"]')
    text = text.replace("implementation [", "implementation [:projects.leaf, " + (":projects.native, " if native else ""))
    text += """  debugKeystore "debug.keystore"
  buildConfig [
    FROM_PROPERTY: { property "sample.property", otherwise "none" },
    FROM_LOCAL: { localProperty "sample.local", otherwise "none" },
    FROM_ENVIRONMENT: { env "SAMPLE_VARIABLE", otherwise "none" },
  ]
  generatedAssets [configs: { from ["config"], into "cfg", include ["**/*.json"] }]
"""
    if steps:
        text += f'  steps [made: {{ tool "tools/copy.wasm", sha256 "{sha256(steps)}", attach "generatedAssets", args ["c"], inputs ["step/input"], outputs ["made"] }}]\n'
    write(app / "tandoor.xdl", text + "}\n")
    write(app / "step/input", "one")
    write(app / "rules.pro", "-keep class tandoor.example.Kept { *; }\n")
    write(app / "config/a.json", "{}\n")
    write(app / "config/notes.txt", "not an asset\n")
    write(app / "src/main/assets/text", "one\n")
    write(app / "src/main/resources/sample/text", "one\n")
    write(app / "src/main/baselineProfiles/startup.txt", "HSPLtandoor/example/MainActivity;-><init>()V\n")
    write(app / "src/release/kotlin/Users.kt", "package tandoor.example\n\nclass Kept { fun users() = 1 }\n")
    write(app / "src/androidTest/kotlin/Device.kt", "package tandoor.example\n\nclass Device\n")
    write(root / "gradle.properties", "sample.property=one\nsample.other=one\n")
    write(root / "local.properties", "sample.local=one\nsample.secret=one\n")
    write(root / "README.md", "one\n")
    for name, more in (("leaf", '  consumerKeepRules ["consumer.pro"]\n'), ("other", "")):
        write(root / name / "tandoor.xdl", f'androidLibrary {{\n  namespace "tandoor.example.{name}"\n{more}}}\n')
        write(root / name / "src/main/kotlin/Code.kt", f"package tandoor.example.{name}\n\nclass Code {{ fun number() = 1 }}\n")
    write(root / "leaf/consumer.pro", "-keep class tandoor.example.leaf.Code { *; }\n")
    write(root / "leaf/src/main/res/values/leaf.xml", '<resources><string name="leaf">one</string></resources>\n')
    if native:
        write(root / "native/tandoor.xdl", f'''androidLibrary {{
  namespace "tandoor.example.native"
  nativeCode {{ cmake "src/main/cpp/CMakeLists.txt", ndk "{native}", abis ["x86_64"] }}
}}
''')
        write(root / "native/src/main/cpp/CMakeLists.txt", "cmake_minimum_required(VERSION 3.22)\nproject(sample CXX)\nadd_library(sample SHARED code.cpp)\ntarget_include_directories(sample PRIVATE ../headers)\n")
        write(root / "native/src/main/cpp/code.cpp", '#include "number.h"\nextern "C" int number() { return NUMBER; }\n')
        write(root / "native/src/main/headers/number.h", "#pragma once\n#define NUMBER 1\n")
    subprocess.run(["tandoor", "lock"], cwd=root, check=True, stdout=subprocess.DEVNULL)
    return bool(steps), bool(native)


class Edits:
    """Changes one thing, compares the keys and the APKs, and changes it back."""

    def __init__(self, root, builds, *args):
        self.root, self.builds, self.args, self.wrong = root, builds, args, []
        self.key, self.said = key(root, *args)
        assert self.key, self.said["unknown"]
        self.apk = build(root, *args) if builds else None
        assert key(root, *args)[0] == self.key, "a build changed the key"

    def __call__(self, expected, name, file, change, part=None, bytes_too=True, env=None):
        """`expected` is "new", "same" or "none". Without `bytes_too` a new key for the same APK is known and accepted."""
        began, path = time.time(), self.root / file
        was = path.read_bytes() if path.is_file() and not path.is_symlink() else None
        above = next(p for p in (path, *path.parents) if p.exists())
        try:
            if callable(change):
                change(path)
            elif isinstance(change, tuple):
                assert change[0].encode() in was, (file, change)
                path.write_bytes(was.replace(*(c.encode() for c in change)))
            else:
                write(path, change)
            now, said = key(self.root, *self.args, env=env)
            got = "none" if not now else "same" if now == self.key else "new"
            parts = moved(self.said, said) if now else said["unknown"]
            good = got == expected and (expected != "new" or not part or parts == [part]) and (expected != "none" or part in " ".join(parts))
            assert str(self.root) not in json.dumps(said), "a path of this machine in the answer"
            apk = ""
            if self.builds and now:
                same = build(self.root, *self.args, env=env) == self.apk
                apk = "same APK" if same else "new APK"
                # The first is what the key promises, the second that it is not careful for nothing.
                good = good and (got == "new" or same) and (got == "same" or not same or not bytes_too)
            print(f"{'ok' if good else 'WRONG':5} {got:4} {apk:8} {time.time() - began:5.1f} s  {name}: {', '.join(parts)}", flush=True)
            if not good:
                self.wrong.append(name)
        finally:
            if was is not None:
                path.unlink(missing_ok=True)
                path.write_bytes(was)
            else:
                path.unlink(missing_ok=True)
                while path.parent != above and above in path.parents:
                    path = path.parent
                    path.rmdir()

    def end(self):
        assert key(self.root, *self.args)[0] == self.key, "an edit was not undone"
        assert not self.wrong, self.wrong


def debug_edits(root, builds, steps, native):
    values = "properties and environment that the build files read"
    main = "src/main/kotlin/tandoor/example"
    e = Edits(root, builds, ":app", "--variant", "debug")
    e("new", "Kotlin of the application", f"app/{main}/MainActivity.kt", ("More", "Less"), ":app src/main/kotlin")
    e("new", "Kotlin of a module below", f"greeting/{main}/greeting/Greeting.kt", ("Pressed once", "Pressed 1"), ":greeting src/main/kotlin")
    e("new", "a new file", f"app/{main}/New.kt", "package tandoor.example\n\nclass New\n", ":app src/main/kotlin")
    e("new", "a new kind of folder", "leaf/src/debug/java/New.java", "package tandoor.example.leaf;\n\nclass New { }\n", ":leaf src/debug/java")
    e("new", "a new manifest for a variant", "app/src/debug/AndroidManifest.xml", '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><uses-permission android:name="android.permission.INTERNET"/></manifest>', ":app src/debug/AndroidManifest.xml")
    e("new", "a resource", "app/src/main/res/values/strings.xml", ("</resources>", '<string name="more">more</string></resources>'), ":app src/main/res")
    e("new", "a resource of a module below", "leaf/src/main/res/values/leaf.xml", ("one", "two"), ":leaf src/main/res")
    e("new", "the manifest", "app/src/main/AndroidManifest.xml", ("<application ", '<application android:allowBackup="false" '), ":app src/main/AndroidManifest.xml")
    e("new", "an asset", "app/src/main/assets/text", "two\n", ":app src/main/assets")
    e("new", "a Java resource", "app/src/main/resources/sample/text", "two\n", ":app src/main/resources")
    e("new", "a native library", "app/src/main/jniLibs/x86_64/libfake.so", b"\x7fELF not really", ":app src/main/jniLibs")
    e("new", "a generated asset", "app/config/a.json", "[]\n", ":app generated assets configs")
    e("new", "another generated asset", "app/config/b/c.json", "[]\n", ":app generated assets configs")
    if steps:
        e("new", "the input of a declared generator", "app/step/input", "two", ":app step made")
    if native:
        e("new", "native code", "native/src/main/cpp/code.cpp", ("return NUMBER", "return NUMBER + 1"), ":native src/main/cpp")
        e("new", "a header beside it", "native/src/main/headers/number.h", ("NUMBER 1", "NUMBER 3"), ":native src/main/headers")
    e("new", "a setting", "app/tandoor.xdl", ("versionCode 1", "versionCode 2"), ":app settings")
    e("new", "a setting for all modules", "tandoor.xdl", ("minSdk 24", "minSdk 26"), None)
    e("new", "a property", "gradle.properties", ("sample.property=one", "sample.property=two"), values)
    e("new", "a local property", "local.properties", ("sample.local=one", "sample.local=two"), values)
    e("new", "a variable", "README.md", "one\n", values, env={"SAMPLE_VARIABLE": "two"})
    if (root.parent / "second.keystore").is_file():
        e("new", "who signs", "app/debug.keystore", (root.parent / "second.keystore").read_bytes(), "signing key")
    e("new", "options of Java", "README.md", "one\n", "environment of the tools", bytes_too=False, env={"JAVA_TOOL_OPTIONS": "-Dsample=1"})
    e("new", "a comment in Kotlin", f"app/{main}/MainActivity.kt", lambda p: write(p, p.read_text() + "// end\n"), ":app src/main/kotlin", bytes_too=False)

    e("same", "a file beside the modules", "README.md", "two\n")
    e("same", "a file in a module that nothing names", "app/notes.txt", "two\n")
    e("new", "a file that the pattern of an asset leaves out", "app/config/notes.txt", "two\n", ":app generated assets configs", bytes_too=False)
    e("same", "code of a module that the application does not have", "other/src/main/kotlin/Code.kt", ("= 1", "= 2"))
    e("same", "settings of that module", "other/tandoor.xdl", ('.other"', '.another"'))
    e("same", "a unit test", "greeting/src/test/kotlin/tandoor/example/greeting/GreetingTest.kt", lambda p: write(p, p.read_text() + "class More\n"))
    e("same", "a test on a device", "app/src/androidTest/kotlin/Device.kt", ("class Device", "class Other"))
    e("same", "code of another variant", "app/src/release/kotlin/Users.kt", ("= 1", "= 2"))
    e("same", "settings of another variant", "app/tandoor.xdl", ("shrinkResources true", "shrinkResources false"))
    e("same", "keep rules, which only R8 reads", "app/rules.pro", "-dontobfuscate\n")
    e("same", "comments and space in a build file", "app/tandoor.xdl", ("versionCode 1", "// a comment\n\n    versionCode   1"))
    e("same", "how lint works", "app/tandoor.xdl", ("versionCode 1", "versionCode 1\n  lint { checkDependencies true }"))
    e("same", "a property that no build file names", "gradle.properties", ("sample.other=one", "sample.other=two"))
    e("same", "a local property that no build file names", "local.properties", ("sample.secret=one", "sample.secret=two"))
    e("same", "a time", "app/src/main/assets/text", lambda p: os.utime(p, (1, 1)))
    e("same", "another variable", "README.md", "one\n", env={"SAMPLE_OTHER": "two"})

    outside = write(root.parent / "outside.txt", "one\n")
    e("none", "a link out of the project", "app/src/main/assets/link", lambda p: p.symlink_to(outside), "leads out of the project")
    e("none", "a link to nowhere", "app/src/main/assets/link", lambda p: p.symlink_to("missing"), "leads nowhere")
    e("none", "a folder behind a link", "leaf/src/debug", lambda p: p.symlink_to(root.parent), "leads out of the project")
    e("new", "a link inside the project", "app/src/main/assets/link", lambda p: p.symlink_to("text"), ":app src/main/assets")
    e("none", "a value from git", "app/tandoor.xdl", ("  buildConfig [\n", "  buildConfig [\n    COMMIT: { git :revision },\n"), "comes from git")
    e("none", "a dependency that is not locked", "leaf/tandoor.xdl", ("consumerKeep", "dependencies { implementation [:libs.junit] }\n  consumerKeep"), "does not fit the build files")
    e("none", "a build file with an error", "leaf/tandoor.xdl", ("namespace", "nonsense"), "")
    e("none", "no keystore", "app/debug.keystore", lambda p: p.unlink(), "")
    if native:
        for word, more in (("execute_process", "execute_process(COMMAND date OUTPUT_VARIABLE x)"), ("add_custom_command", "add_custom_command(TARGET sample POST_BUILD COMMAND date)"),
                           ("a way that cannot be followed", 'include("${SOMEWHERE}/../more.cmake")')):
            e("none", f"CMake with {word}", "native/src/main/cpp/CMakeLists.txt", lambda p, more=more: write(p, p.read_text() + more + "\n"), word)
    e.end()


def release_edits(root, builds):
    assert not (root / ".git").exists(), "without a commit, two builds of the same files are the same"
    e = Edits(root, builds, ":app", "--variant", "release")
    e("new", "keep rules", "app/rules.pro", "-keep class tandoor.example.** { *; }\n", ":app rules.pro")
    e("new", "keep rules of a module below", "leaf/consumer.pro", "\n", ":leaf consumer.pro")
    e("new", "a baseline profile", "app/src/main/baselineProfiles/startup.txt", "HSPLtandoor/example/MainActivity;->onCreate(Landroid/os/Bundle;)V\n", ":app src/main/baselineProfiles")
    e("new", "code for users", "app/src/release/kotlin/Users.kt", ("= 1", "= 2"), ":app src/release/kotlin")
    e("same", "code for debugging", "app/src/debug/kotlin/Debug.kt", "package tandoor.example\n\nclass Debug\n")
    e("none", "keep rules that name a file", "app/rules.pro", "-include more.pro\n", "name another file")
    e.end()


def commits(root, builds, native):
    """The key of a commit is that of a new checkout of it, whatever lies around in this one."""
    write(root / ".gitignore", ".tandoor/\nlocal.properties\n")
    git(root, "init", "-q", "-b", "main")
    git(root, "add", "-A")
    git(root, "commit", "-qm", "one")
    debug, release = (":app", "--variant", "debug"), (":app", "--variant", "release")
    first = git(root, "rev-parse", "HEAD")
    keys = {v: key(root, *v)[0] for v in (debug, release)}
    assert all(keys.values())
    write(root / "app/src/main/assets/text", "not committed\n")
    write(root / "app/src/main/assets/new", "not added\n")
    for v in (debug, release):
        assert key(root, *v)[0] != keys[v]
        assert key(root, *v, "--commit", "HEAD")[0] == keys[v], f"{v}: a commit has another key than its checkout"
    git(root, "commit", "-qam", "two")
    (root / "app/src/main/assets/new").unlink()
    write(root / "README.md", "nothing for the application\n")
    git(root, "commit", "-qam", "three")
    second = git(root, "rev-parse", "HEAD^")
    keys2 = {v: key(root, *v)[0] for v in (debug, release)}
    assert key(root, *debug, "--commit", first)[0] == keys[debug] != keys2[debug] == key(root, *debug, "--commit", second)[0]
    # A release names its commit, so each one has a key of its own, unless nobody cares.
    now, then = key(root, *release), key(root, *release, "--commit", second)
    assert now[0] != then[0] and moved(now[1], then[1]) == ["commit noted in the application"]
    now, then = key(root, *release, "--ignore-commit"), key(root, *release, "--ignore-commit", "--commit", second)
    assert now[0] == then[0] and now[1]["ignored"], "the same sources in another commit"
    status = git(root, "status", "--porcelain")
    with TemporaryDirectory() as temp:
        copy = Path(temp).resolve() / "elsewhere/copy"
        git(root, "clone", "-q", str(root), str(copy))
        git(copy, "checkout", "-q", "--detach", first)
        shutil.copy(root / "local.properties", copy)
        for v in (debug, release):
            assert moved(key(copy, *v)[1], key(root, *v, "--commit", first)[1]) == ([FOLDERS] if native else []), v
        if builds and not native:
            there = Path(temp).resolve() / "there"
            whole(copy, there)
            assert key(there, *debug)[0] == key(copy, *debug)[0] and build(there, *debug) == build(copy, *debug), "another APK in another folder"
            git(copy, "checkout", "-q", second)
            assert build(there, *release) != build(copy, *release), "two commits with the same release"
    assert git(root, "status", "--porcelain") == status, "the checkout was touched"
    left = subprocess.run(["tandoor", "key", *debug, "--commit", "no-such-commit"], cwd=root, capture_output=True, text=True)
    assert left.returncode and not left.stdout and "does not have the commit" in left.stderr, left
    print("ok    commits, other folders and what is not committed", flush=True)


def bundle_fixture(root):
    """An application with dynamic features and asset packs, whose bundle has much that no APK has."""
    from features_assetpacks import SOURCES, TANDOOR
    for name, text in {**SOURCES, **TANDOOR}.items():
        write(root / name, text.replace("tools { kotlin", 'tools { androidBuildTools "36.0.0", kotlin'))
    app = root / "app/tandoor.xdl"
    app.write_text(app.read_text().replace("androidApplication {", 'androidApplication {\n  debugKeystore "debug.keystore"', 1))
    keystore(root / "app/debug.keystore")
    subprocess.run(["tandoor", "lock", "--variant", "release"], cwd=root, check=True, stdout=subprocess.DEVNULL)
    return SOURCES


def bundle_edits(root, builds, sources):
    """Every file of the features and packs, one after another."""
    e = Edits(root, builds, ":app", "--variant", "release", "--bundle")
    assert e.key != key(root, ":app", "--variant", "release")[0], "an APK and a bundle with one key"
    more = {".kt": "\nclass Added%s\n", ".xml": "<!-- %s -->\n", ".java": "// %s\n", ".pro": "-keep class sample.%s\n"}
    for name in sorted(sources):
        module, inside = name.split("/", 1)
        kind = "/".join(inside.split("/")[:3]) if inside.startswith("src/") else inside
        text = more.get(Path(name).suffix, "%s\n") % "One"
        same = "/src/test/" in name
        # Comments change no bundle, and R8 drops a class that nobody uses.
        e("same" if same else "new", "a file", name, lambda p, text=text: write(p, p.read_text() + text), None if same else f":{module} {'assets' if module in ('startpack', 'levels') else kind}",
          bytes_too="assets/" in name)
    e("new", "how a pack is delivered", "levels/tandoor.xdl", ("on-demand", "fast-follow"))
    e("new", "a setting of a feature", "extras/tandoor.xdl", ("buildConfig [:]", 'buildConfig [MORE: "x"]'), ":extras settings", bytes_too=False)
    e.end()


def whole(root, to):
    """All files of the project, and its commit."""
    shutil.copytree(root, to, symlinks=True, ignore=lambda d, names: [n for n in names if n in OUTPUTS and Path(d) == root])
    note_commit(root, to)


def note_commit(root, to):
    head = root / ".git/HEAD"
    if head.is_file():
        # A copy has nothing but this file.
        text = head.read_text().strip()
        write(to / ".git/HEAD", (text if re.fullmatch("[0-9a-f]{40}", text) else git(root, "rev-parse", "HEAD")) + "\n")


def copy_of(root, to, args):
    """The project with nothing but the files that the key names."""
    k, said = key(root, *args)
    assert k, said["unknown"]
    for name in {*said["files"], *said["model"]}:
        (to / name).parent.mkdir(parents=True, exist_ok=True)
        # Links count with their target, which is in the list, too.
        shutil.copy2(root / name, to / name, follow_symlinks=False)
    note_commit(root, to)
    return k, len(said["files"])


def cut(root, args):
    build_args = [a for a in args if a != "--ignore-commit"]
    with TemporaryDirectory() as temp:
        temp = Path(temp).resolve()
        full, copy = temp / "full", temp / "cut"
        whole(root, full)
        k, files = copy_of(root, copy, args)
        before = sum(p.is_file() for p in full.rglob("*"))
        assert files < before, "nothing was left out"
        for r in (full, copy):
            without_lint(r, args)
            parts = moved(key(root, *args)[1], key(r, *args)[1])
            assert parts in ([], [FOLDERS]), parts
        shas = []
        # Native code notes its folder, so then both are built in the same one, after another.
        for r in (full, copy):
            place = temp / "same" if parts else r
            if parts:
                r.rename(place)
            k = key(place, *args)[0]
            shas.append((k, build(place, *build_args)))
            assert key(place, *args)[0] == k, "a build changed the key"
            if parts:
                place.rename(temp / f"built-{r.name}")
        (k, a), b = shas
        assert (k, a) == b, "another APK without the files that the key leaves out"
    print(f"ok    the same APK {a[:12]} from all {before} files and from the {files} of the key", flush=True)


CALL = re.compile(r'^(\d+) +(\w+)\((?:(AT_FDCWD|\d+)(?:<((?:[^>\\]|\\.)*)>)?, )?"((?:[^"\\]|\\.)*)"(.*)$')


def raw(text):
    return ast.literal_eval(f'b"{text}"').decode("utf-8", "surrogateescape") if text else ""


CHILD = re.compile(r"^(\d+) +(?:clone3?|v?fork)\((.*)\) += (\d+)")
FOLDER = re.compile(r"^(\d+) +fchdir\(\d+<((?:[^>\\]|\\.)*)>\) += 0")


def lines_of(trace):
    """The calls in the order in which they ended, each in one piece."""
    begun = {}
    with open(trace, encoding="utf-8", errors="surrogateescape") as lines:
        for line in lines:
            thread = line.split(" ", 1)[0]
            if " resumed>" in line and thread in begun:
                line = begun.pop(thread) + line.split(" resumed>", 1)[1]
            elif "<unfinished ...>" in line:
                begun[thread] = line.split("<unfinished ...>")[0]
                continue
            yield line
    yield from begun.values()


def asked(trace, cwd):
    """Every path with whether something was there, whether it was listed and whether it was opened."""
    seen, family = {}, {}
    for line in lines_of(trace):
        if m := CHILD.match(line):
            family[m[3]] = m[1], "CLONE_FS" in m[2]
    # A thread is in the folder of its process, and a new process starts in the folder of the one that started it.
    places = {}

    def process(thread):
        while thread in family and family[thread][1]:
            thread = family[thread][0]
        return thread

    def place(thread):
        p = process(thread)
        if p not in places:
            places[p] = place(family[p][0]) if p in family else str(cwd)
        return places[p]

    for line in lines_of(trace):
        if m := CHILD.match(line):
            # CMake goes to a folder, starts a compiler there and goes back, maybe before the compiler asks for its first file.
            if m[3] == process(m[3]):
                places.setdefault(m[3], place(m[1]))
            continue
        if m := FOLDER.match(line):
            places[process(m[1])] = raw(m[2])
            continue
        if not (m := CALL.match(line)):
            continue
        thread, call, at, folder, text, rest = m.groups()
        path = os.path.normpath(os.path.join(raw(folder) or place(thread), raw(text)))
        failed = re.search(r"= -1 (ENOENT|ENOTDIR)", rest)
        if call == "chdir" and re.search(r"= 0", rest):
            places[process(thread)] = path
        there, listed, opened = seen.get(path, (False, False, False))
        seen[path] = (there or not failed, listed or "O_DIRECTORY" in rest and not failed, opened or call in ("open", "openat", "openat2", "execve"))
    return seen


def elsewhere(path, there):
    """Why a path outside the project cannot change an APK without changing the key, or None."""
    sdk, java, home = Path(os.environ["ANDROID_HOME"]).resolve(), Path(os.environ["JAVA_HOME"]).resolve(), Path.home()
    store = Path(os.environ.get("TANDOOR_STORE") or home / ".cache/tandoor").resolve()
    p = Path(path)
    if any(p == j or j in p.parents for j in (java, Path(os.environ["JAVA_HOME"]))):
        return "the JDK, which `release` and `lib/modules` stand for"
    if re.match(re.escape(str(sdk)) + r"/platforms/[^/]+(/(android\.jar|uiautomator\.jar|optional(/.*)?))?$", path):
        return "classes of the platform, which are in the key"
    if re.match(re.escape(str(sdk)) + r"/(build-tools|ndk|cmake)/[^/]+(/|$)", path):
        return "packages of the SDK, which `source.properties` stands for"
    if p == store or store in p.parents:
        return "the store: downloads with the checksum of the lock, and what was made from them"
    if any(p in d.parents for d in (sdk, java, store)) or path == str(sdk):
        return "folders above those"
    if path in (str(home / ".hotspotrc"), str(home / ".hotspot_compiler")):
        return "files that Java only reads when an option says so"
    if re.match(r"/(proc|sys|dev|etc|bin|lib|lib32|lib64|run|system|opt/rh|usr/(s?bin|lib|lib32|lib64|libexec|local/(s?bin|lib)|share/(locale|zoneinfo|terminfo|gcc)))(/|$)", path) or p.name.startswith("ld.so"):
        return "the operating system"
    if re.match(r"/(tmp|var/tmp)(/|$)", path):
        return "temporary files, which the build makes itself"
    if not there and p.parent in map(Path, os.environ["PATH"].split(":")):
        return "programs that are looked for in PATH"
    if path == str(home / ".gradle/gradle.properties"):
        return "Gradle's own properties, whose values are in the key like those of the project"
    if path == str(home / ".accessibility.properties") and not there:
        return "the JDK, which `release` and `lib/modules` stand for"
    if not there and re.match(re.escape(str(store.parent)) + r"/lib64(/|$)", path):
        return "libraries that the system looks for beside aapt2"
    if there and p.is_dir() and (p == Path.cwd() or p in Path.cwd().parents):
        return "the folder in which this test was started"
    if p == Path(shutil.which("tandoor")).resolve() or p == Path(shutil.which("tandoor")):
        return "Tandoor itself"
    return None


def kind(path, root, plain):
    p = Path(path)
    if plain or root not in p.parents:
        return path
    parts = p.relative_to(root).parts
    known = ("src", "build", "res", "assets", "libs", "kotlin", "java", "main", "debug", "release", "commonMain", "androidMain", "gradle", "resources")
    return "/".join(["PROJECT", *(x if x in known else "*" for x in parts[:-1]), parts[-1] if len(parts) == 1 or parts[-1] in known else "*" + p.suffix])


def reads(root, args, plain=False):
    if not shutil.which("strace"):
        sys.exit("needs strace")
    build_args = [a for a in args if a != "--ignore-commit"]
    with TemporaryDirectory() as temp:
        temp, before = Path(temp).resolve(), key(root, *args)[1]
        whole(root, temp / "project")
        root = temp / "project"
        without_lint(root, args)
        k, said = key(root, *args)
        assert k and moved(before, said) in ([], [FOLDERS]), said["unknown"]
        expected = build(root, *build_args)
        # In the same folder, because native code notes it.
        out = root / ".tandoor"
        shutil.rmtree(out)
        r = subprocess.run(["strace", "-f", "-qq", "-y", "--seccomp-bpf", "-s", "4096", "-e", "trace=%file,fchdir,clone,clone3,fork,vfork", "-o", temp / "trace",
                            "tandoor", "build", *build_args, "--once", "--locked", "--offline", "--json"], cwd=root, text=True, stdout=subprocess.PIPE,
                           stderr=subprocess.DEVNULL, env={**os.environ, "TANDOOR_CACHE": "off"})
        report = json.loads(r.stdout)
        assert report["ok"] and sha256(root / made(report)) == expected, "another APK under strace"
        seen = asked(temp / "trace", root)
        (temp / "trace").unlink()
        ours = {str(root / f) for f in {*said["files"], *said["model"]}}
        above = {str(a) for f in ours for a in Path(f).parents}
        opened = {p for p, (there, _, opened) in seen.items() if there and opened and p in ours}
        assert len(seen) > 500 and len(opened) > len(ours) / 4, (len(seen), len(opened), len(ours), "strace saw too little")
        why, wrong, holes, folders = Counter(), Counter(), [], []
        for path, (there, listed, was_opened) in seen.items():
            p = Path(path)
            if p == out or out in p.parents:
                why["outputs of this build"] += 1
            elif p == root / ".git" or root / ".git" in p.parents:
                why["the commit, a part of its own"] += 1
            elif root in p.parents or p == root:
                if path in ours:
                    why["files of the key"] += 1
                elif not there and p.name in ("gradle.properties", "local.properties"):
                    why["properties, whose values are in the key"] += 1
                elif not there:
                    holes.append(p)
                elif p.is_dir():
                    folders.append((p, listed))
                elif p.parent == root and p.name.isdigit() and not p.exists():
                    why["counters of the JVM, which it opens by number after going to their folder in /tmp"] += 1
                else:
                    wrong[kind(path, root, plain) + (" opened" if was_opened else " looked at")] += 1
            elif reason := elsewhere(path, there):
                why[reason] += 1
            elif p in root.parents:
                why["folders above the project"] += 1
            else:
                wrong[path + (" listed" if listed else " opened" if was_opened and there else " looked at" if there else " (absent)")] += 1

        # A file that comes to be where the build looked, or in a folder that it lists, has to change the key.
        def probe(work):
            copy, places, k = work
            found = Counter()
            for p, what in places:
                at = copy / p.relative_to(root)
                if any(a.is_file() for a in at.parents if copy in a.parents):
                    found["ok", "places below a file"] += 1
                    continue
                first = next(a for a in (at, *at.parents) if not a.exists())
                at.parent.mkdir(parents=True, exist_ok=True)
                at.write_bytes(b"probe\n")
                changed = key(copy, *args)[0] != k
                shutil.rmtree(first) if first.is_dir() else first.unlink()
                if not changed and at.name == "TandoorProbe.kt":
                    # The search for modules goes through all folders. The key makes the same one, so it finds a bad build file here.
                    probe = at.parent / "probe"
                    if key_with(copy, probe / "TandoorProbe.txt", args) != k:
                        changed, what = True, "folders whose Kotlin files are no input, but other new files change the key"
                    elif key_with(copy, probe / "tandoor.xdl", args) != k:
                        changed, what = True, "folders that are searched for modules, by the key as well"
                    elif p.parent.name == "src" and "composeResources" in (p.parents[1] / "tandoor.xdl").read_text():
                        # A place that is not supported is an error, and then there is no APK.
                        changed, what = True, "folders in which Compose looks for resources that it would refuse"
                found["ok" if changed else "bad", what if changed else kind(str(p), root, plain) + f" ({what})"] += 1
            return found

        places = [(p, "places where nothing is, and a file changes the key") for p in holes]
        places += [(d / "TandoorProbe.kt", "folders that are listed, and a new file in them changes the key") for d, listed in folders if listed]
        why["folders that are only looked at"] += sum(not listed for _, listed in folders)
        n = min(8, os.cpu_count() or 2)
        copies = [temp / f"copy{i}" for i in range(n)]
        same = []
        for c in copies:
            copy_of(root, c, args)
            now, answer = key(c, *args)
            assert moved(said, answer) in ([], [FOLDERS])
            same.append(now)
        with ThreadPoolExecutor(n) as pool:
            for found in pool.map(probe, [(c, places[i::n], same[i]) for i, c in enumerate(copies)]):
                for (good, what), count in found.items():
                    if good == "ok":
                        why[what] += count
                    else:
                        wrong[what] += count
    print(f"{len(seen)} paths in all, {len(opened)} of {len(ours)} files of the key were opened")
    for reason, count in why.most_common():
        print(f"{count:7} {reason}")
    unexplained = {w: c for w, c in wrong.items() if not any(re.fullmatch(p, w) for p in HARMLESS)}
    for w, c in wrong.most_common(80):
        print(f"{c:7} {'UNEXPLAINED' if w in unexplained else 'harmless:'} {w}{'' if w in unexplained else ': ' + next(t for p, t in HARMLESS.items() if re.fullmatch(p, w))}")
    if unexplained:
        sys.exit(f"{len(unexplained)} kinds of paths are neither in the key nor explained")
    print("ok    everything that the build asked for is in the key or explained", flush=True)


# What a build looks at in the project although it cannot change the APK.
HARMLESS = {}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--no-build", action="store_true", help="only compare keys")
    parser.add_argument("what", nargs="*")
    o, rest = parser.parse_known_args()
    if o.what[:1] in (["cut"], ["reads"]):
        global SAMPLE
        SAMPLE = False
        return {"cut": cut, "reads": reads}[o.what[0]](Path(o.what[1]).resolve(), [*o.what[2:], *rest])
    parts = o.what or ["debug", "release", "bundle", "files"]
    assert not rest and set(parts) <= {"debug", "release", "bundle", "files"}, "unknown arguments"
    with TemporaryDirectory() as folder:
        folder = Path(folder).resolve()
        if "bundle" in parts:
            root = folder / "bundle"
            bundle_edits(root, not o.no_build, bundle_fixture(root))
            if not o.no_build:
                cut(root, [":app", "--variant", "release", "--bundle"])
        if parts == ["bundle"]:
            return
        root = folder / "project"
        steps, native = fixture(root)
        keystore(folder / "second.keystore")
        if "debug" in parts:
            debug_edits(root, not o.no_build, steps, native)
        if "release" in parts:
            release_edits(root, not o.no_build)
        if "files" in parts:
            if not o.no_build:
                for variant in ("debug", "release"):
                    cut(root, [":app", "--variant", variant])
                    if shutil.which("strace"):
                        reads(root, [":app", "--variant", variant], plain=True)
                    else:
                        print("no strace here, so nothing watched what the build read", flush=True)
            commits(root, not o.no_build, native)
            if native:
                root = folder / "no-native"
                fixture(root, with_native=False)
                commits(root, not o.no_build, False)


if __name__ == "__main__":
    main()
