#!/usr/bin/env python3
"""D8 and R8 as a program compiled ahead of time, for one version of R8. See BINARIES.md.

    native_program.py key PROJECT                 the key of the program for the project's version of R8 (see native.rs)
    native_program.py make PROJECT OUT ARGS...    trains it with `tandoor build ARGS` in both variants, and writes OUT and OUT.gz
    native_program.py check PROJECT OUT ARGS...   the same builds with and without it must make the same files

Both need JAVA_HOME and TANDOOR (the engine), and `make` also GRAALVM_HOME and a machine with nothing else to do.
"""
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from zipfile import ZipFile

WORKER = Path(__file__).resolve().parent / "worker"
# What decides how the steps of the program work. native.rs has the same list.
SOURCES = [WORKER / "native/tandoor/Native.java", *(WORKER / f"src/tandoor/{n}.java" for n in
           ("ClassFiles", "D8Tool", "Dex", "R8Tool", "Shrink", "Tools", "Transform", "Worker"))]
# Named by Worker and Transform, but never reached from Native.
MORE = [WORKER / f"src/tandoor/{n}.java" for n in ("Kotlin", "Names", "Javac", "BundleSign")]
SIZES = ("-Xmx6g", "-Xss8m")


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def jars(project, tool):
    """{SHA-256: file name} of the jars of a tool in tandoor.lock."""
    text = (Path(project) / "tandoor.lock").read_text()
    section = re.search(rf"^\[tool {re.escape(tool)}\]\n((?:.+\n)*)", text, re.M)
    if not section:
        raise ValueError(f"tandoor.lock has no tool {tool}")
    found = {}
    for name in section[1].split():
        for line in re.findall(rf"^library {re.escape(name)} (.+)$", text, re.M):
            file, digest = line.split()[:2]
            found[digest] = file
    return found


def key(sums):
    lines = [*map(sha256, SOURCES), *sorted(sums)]
    return hashlib.sha256("".join(f"{x}\n" for x in lines).encode()).hexdigest()


def on_disk(project, tool):
    store = Path(os.environ.get("TANDOOR_STORE") or Path.home() / ".cache/tandoor")
    gradle = Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle") / "caches/modules-2/files-2.1"
    paths = []
    for digest, name in jars(project, tool).items():
        places = [store / "files" / digest / name, *gradle.glob(f"*/*/*/*/{name}")]
        path = next((p for p in places if p.is_file() and sha256(p) == digest), None)
        if path is None:
            raise ValueError(f"{name} is not on this machine: build the project once")
        paths.append(path)
    return paths


def compile_classes(project, to, java_home):
    """The class path of the program: its own classes and the jars of D8 and R8."""
    d8, api = on_disk(project, "d8"), on_disk(project, "worker")
    # As in engine.rs: Kotlin 2.4 has builders where there were operations to change.
    builders = any("org/jetbrains/kotlin/buildtools/api/jvm/operations/JvmCompilationOperation$Builder.class" in ZipFile(j).namelist() for j in api)
    calls = WORKER / f"src/tandoor/{'Calls24' if builders else 'Calls23'}.java"
    subprocess.run([Path(java_home) / "bin/javac", "--release", "17", "-nowarn", "-proc:none", "-d", to, "-cp",
                    ":".join(map(str, [*d8, *api])), *SOURCES, *MORE, calls], check=True)
    return ":".join(map(str, [to, *d8]))


def header(code):
    """Of a class file: its name, its superclass and interfaces, and whether a field has an annotation that is kept for run time."""
    count, at, pool, i = struct.unpack_from(">H", code, 8)[0], 10, {}, 1
    while i < count:
        tag = code[at]
        if tag == 1:
            size = struct.unpack_from(">H", code, at + 1)[0]
            pool[i] = code[at + 3:at + 3 + size]
            at += size
        elif tag == 7:
            pool[i] = struct.unpack_from(">H", code, at + 1)[0]
        at += {1: 3, 7: 3, 8: 3, 16: 3, 19: 3, 20: 3, 15: 4, 5: 9, 6: 9}.get(tag, 5)
        i += 2 if tag in (5, 6) else 1
    name, above, interfaces = struct.unpack_from(">HHH", code, at + 2)
    parents = [p for p in (above, *struct.unpack_from(f">{interfaces}H", code, at + 8)) if p]
    at += 8 + 2 * interfaces
    fields, at, marked = struct.unpack_from(">H", code, at)[0], at + 2, False
    for _ in range(fields):
        attributes, at = struct.unpack_from(">H", code, at + 6)[0], at + 8
        for _ in range(attributes):
            attribute, size = struct.unpack_from(">HI", code, at)
            marked |= pool[attribute] == b"RuntimeVisibleAnnotations"
            at += 6 + size
    text = lambda index: pool[pool[index]].decode()
    return text(name), [text(p) for p in parents], marked


def records(paths):
    """R8 writes r8.json from classes and names of fields that it looks up as it runs. An app that trains the program reaches only some
    of these classes, so all come from the jars: those with marked fields, those behind R8's interfaces for this file, and what extends them."""
    parents, found = {}, set()
    for path in paths:
        with ZipFile(path) as jar:
            for n in jar.namelist():
                if n.endswith(".class") and not n.startswith("META-INF/") and not n.endswith("module-info.class"):
                    name, above, marked = header(jar.read(n))
                    parents[name] = above
                    if marked or name.startswith("com/android/tools/r8/metadata/"):
                        found.add(name)
    while more := {n for n, above in parents.items() if n not in found and not found.isdisjoint(above)}:
        found |= more
    return {"reflection": [{"type": n.replace("/", "."), "allDeclaredFields": True, "allDeclaredConstructors": True, "allDeclaredMethods": True} for n in sorted(found)]}


def script(path, command):
    """A program for TANDOOR_NATIVE that is not replaced by its command. Tandoor kills the shell at the end of a build,
    and the command ends by itself because nobody writes to it any more. So it can still write down what it learned."""
    path.write_text(f"#!/bin/sh\n{command}\n")
    path.chmod(0o755)
    return path


def wait_for(folder, pattern, seconds=300):
    """The files that such commands leave, once all processes are done with them."""
    end, last = time.monotonic() + seconds, None
    while time.monotonic() < end:
        now = sorted((str(f), f.stat().st_size) for f in folder.glob(pattern))
        if now and now == last and all(size for _, size in now):
            return [f for f, _ in now]
        last = now
        time.sleep(5)
    raise RuntimeError(f"nothing came to {folder}/{pattern}")


def files_store():
    return Path(os.environ.get("TANDOOR_STORE") or Path.home() / ".cache/tandoor") / "files"


def clean_build(project, program, folder, variant, args, **env):
    """A build that finds nothing but the files from outside, so that D8 and R8 see every library and class."""
    folder.mkdir()
    store = folder / "store"
    store.mkdir()
    (store / "files").symlink_to(files_store())
    env = dict(os.environ, TANDOOR_NATIVE=str(program), TANDOOR_CACHE="off", TANDOOR_STORE=str(store), TANDOOR_OUT=str(folder / "out"), **env)
    extra = []
    r = subprocess.run([os.environ["TANDOOR"], "build", *args, "--variant", variant, "--once", "--locked", *extra], cwd=project, env=env, text=True, capture_output=True)
    events = [item for file in (folder / "out").rglob("native-counts") for item in file.read_text().splitlines()]
    print("PROBE shrink", events.count("shrink"), "failed", events.count("failed"), "status", r.returncode)
    for log in (folder / "out").rglob("program.log"):
        # The program ends when it looks up something that nobody listed, and Java does the step again. Here that is a mistake.
        if re.search(r"Missing\w*Registration", log.read_text(errors="replace")):
            text = log.read_text(errors="replace")
            print("PROBE registration", sorted(set(re.findall(r"Missing\w*Registration\w*|META-INF/services/javax\.xml\.[a-zA-Z.]+|javax\.xml\.[a-zA-Z.]+", text)))[:10])
            raise RuntimeError("missing registration")
    if r.returncode or not events.count("shrink") or events.count("failed"):
        raise RuntimeError(f"the {variant} build with {program} failed:\n{r.stdout[-3000:]}{r.stderr[-3000:]}")
    return outputs(folder)


def outputs(folder):
    """What people and later steps read, without the records of the build itself, such as why.json with its time and order of steps."""
    skip = {"state.json", "worker.log", "worker.pid", "program.log", "program.pid", "apk-state", "ic", "why.json"}
    # R8 lists resources in the order of a hash table with identities, which differs between any two runs.
    skip.add("resources.txt")
    # Of the store only what D8 makes: archives by aapt2 hold the time.
    places = [folder / "out", *(folder / "store" / n for n in ("dex", "synthetics", "desugaring", "desugared"))]
    return {str(f.relative_to(folder)): sha256(f) for p in places for f in sorted(p.rglob("*")) if f.is_file() and not skip & set(f.relative_to(p).parts)}


def compare(usual, made, what):
    different = sorted(k for k in usual.keys() | made.keys() if usual.get(k) != made.get(k))
    if different or not usual:
        raise ValueError(f"{what}: {len(different)} files differ, such as {different[:20]}")


def check(project, program, args):
    with tempfile.TemporaryDirectory(prefix="native-program-") as tmp:
        for variant in (os.environ["VARIANT"],):
            # With a mark for each start, because Tandoor would hide a program that does not run.
            mark = Path(tmp) / "started"
            wrapped = script(Path(tmp) / f"program-{variant}", f'echo >> "{mark}"; "{Path(program).resolve()}" "$@"')
            found = []
            for how in ("off", wrapped):
                # In the same folder, because Kotlin's records name the sources that were generated there.
                found.append(clean_build(project, how, Path(tmp) / "build", variant, args))
                shutil.rmtree(Path(tmp) / "build")
            if not mark.is_file():
                raise ValueError("the program was not used")
            mark.unlink()
            compare(*found, variant)
            print(f"{variant}: the same {len(found[0])} files")


def make(project, out, args):
    graal, java = (os.environ[n] for n in ("GRAALVM_HOME", "JAVA_HOME"))
    project, out = Path(project).resolve(), Path(out).resolve()
    with tempfile.TemporaryDirectory(prefix="native-program-") as tmp:
        tmp = Path(tmp)
        (tmp / "classes").mkdir()

        def builds(program, name):
            for variant in (os.environ["VARIANT"],):
                clean_build(project, program, tmp / f"{name}-{variant}", variant, args)
                shutil.rmtree(tmp / f"{name}-{variant}")

        class_path = compile_classes(project, tmp / "classes", java)

        def image(name, *flags):
            subprocess.run([f"{graal}/bin/native-image", "-cp", class_path, "--no-fallback", "-H:+UnlockExperimentalVMOptions",
                            f"-H:ConfigurationFileDirectories={','.join(configs)}", r"-H:IncludeResources=(?!.*\.class$).*",
                            "--exact-reachability-metadata", "-march=x86-64-v3", "--gc=G1", *flags, "-o", tmp / name, "tandoor.Native"], cwd=tmp, check=True)
            return tmp / name

        # Which classes R8 finds by name, and which resources it reads.
        (tmp / "config").mkdir()
        builds(script(tmp / "trace", f'"{graal}/bin/java" "-agentlib:native-image-agent=config-output-dir={tmp}/config/$$" -XX:+IgnoreUnrecognizedVMOptions "$@" -cp "{class_path}" tandoor.Native'), "trace")
        configs = [str(Path(f).parent) for f in wait_for(tmp / "config", "*/reachability-metadata.json")]
        (tmp / "records").mkdir()
        metadata = records(on_disk(project, "d8"))
        metadata["resources"] = [{"glob": "META-INF/services/javax.xml.stream.XMLInputFactory"}]
        (tmp / "records/reachability-metadata.json").write_text(json.dumps(metadata))
        print("PROBE recorded XML lookup", any("XMLInputFactory" in (Path(d) / "reachability-metadata.json").read_text() for d in configs))
        configs.append(str(tmp / "records"))
        # What is hot.
        (tmp / "profiles").mkdir()
        slow = image("instrumented", "--pgo-instrument")
        builds(script(tmp / "train", f'"{slow}" "$@" "-XX:ProfilesDumpFile={tmp}/profiles/$$.iprof"'), "train")
        profiles = wait_for(tmp / "profiles", "*.iprof")
        program = image("program", "-O3", f"--pgo={','.join(profiles)}")
        shutil.copy2(program, out)


if __name__ == "__main__":
    what, project, *rest = sys.argv[1:]
    if what == "key":
        print(key(jars(project, "d8")))
    elif what == "make":
        make(project, rest[0], rest[1:])
    elif what == "check":
        check(project, rest[0], rest[1:])
    else:
        sys.exit(__doc__)
