#!/usr/bin/env python3
"""Build and check a private debug D8 or experimental R8 program. See BINARIES.md."""
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

WORKER = Path(__file__).resolve().parent / "worker"
SOURCES = [WORKER / "native/tandoor/Native.java", *(WORKER / f"src/tandoor/{n}.java" for n in
           ("ClassFiles", "D8Tool", "Dex", "Tools", "Transform", "Worker"))]


SHRINK = [WORKER / "native-r8/tandoor/Native.java", WORKER / "src/tandoor/R8Tool.java", WORKER / "src/tandoor/Shrink.java"]


def sha256(path):
    h = hashlib.sha256()
    with Path(path).open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def jars(project, tool):
    text = (Path(project) / "tandoor.lock").read_text()
    section = re.search(rf"^\[tool {re.escape(tool)}\]\n((?:.+\n)*)", text, re.M)
    if not section:
        raise ValueError(f"tandoor.lock has no tool {tool}")
    for name in section[1].split():
        lines = re.findall(rf"^library {re.escape(name)} (.+)$", text, re.M)
        if not lines:
            raise ValueError(f"missing library {name}")
        for line in lines:
            file, digest = line.split()[:2]
            if not re.fullmatch("[0-9a-f]{64}", digest) or not re.fullmatch(r"[\w.+-]+\.jar", file):
                raise ValueError("invalid tool jar")
            yield name, file, digest


def key(project, shrink=None):
    lines = [*map(sha256, [__file__, *SOURCES]),
             *(f"d8 {n} {d}" for n, _, d in jars(project, "d8"))]
    if shrink:
        lines.extend([*map(sha256, [WORKER.parent / "native_r8.py", *SHRINK]),
                      sha256(Path(project) / "tandoor.lock"), *shrink])
    return hashlib.sha256("".join(f"{x}\n" for x in lines).encode()).hexdigest()


def store():
    return Path(os.environ.get("TANDOOR_STORE") or Path.home() / ".cache/tandoor").resolve()


def on_disk(project, tool):
    gradle = Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle") / "caches/modules-2/files-2.1"
    paths = []
    for _, name, digest in jars(project, tool):
        places = [store() / "files" / digest / name, *gradle.glob(f"*/*/*/*/{name}")]
        path = next((p for p in places if p.is_file() and sha256(p) == digest), None)
        if path is None:
            raise ValueError(f"{name} is not on this machine. Build the locked debug project once.")
        paths.append(path)
    return paths


def image_sources(folder, shrink=None):
    """Specialize temporary copies only. JVM stack traces include worker method names and line numbers."""
    folder.mkdir()
    for source in ([*SHRINK, *SOURCES[1:]] if shrink else SOURCES):
        if source.name == "Worker.java":
            # The rest of the worker needs Kotlin and is unreachable in the image.
            start, end = "Map<String, Step> steps = Map.ofEntries(", "var pool = Executors.newCachedThreadPool("
            body = "Map<String, Step> steps = Native.steps();"
        elif source.name == "Tools.java":
            # Native Image cannot open the builder jar in a new class loader.
            start, end = "var l = loader(jars);", "    }\n    /** The tool sees its own loader"
            body = "return type.cast(Native.make(cls));"
        else:
            yield source
            continue
        text = source.read_text()
        if text.count(start) != 1 or text.count(end) != 1 or text.index(start) >= text.index(end):
            raise ValueError(f"review the native binding for {source.name}")
        copy = folder / source.name
        copy.write_text(text[:text.index(start)] + body + "\n" + text[text.index(end):])
        yield copy


def compile_classes(project, to, shrink=None):
    d8 = on_disk(project, "d8")
    sources = list(image_sources(to.parent / "binding", shrink))
    subprocess.run([Path(os.environ["JAVA_HOME"]) / "bin/javac", "--release", "17", "-nowarn", "-proc:none", "-d", to,
                    "-cp", os.pathsep.join(map(str, d8)), *sources], check=True)
    return os.pathsep.join(map(str, [to, *d8]))


def manifest(project, folder, shrink=None, **details):
    data = dict(key=key(project, shrink), program=sha256(folder / ("r8" if shrink else "d8")), target="linux-x86-64-v3",
                jars=list(jars(project, "d8")), lock=sha256(project / "tandoor.lock"), **details)
    if shrink:
        data.update(variant=shrink[0], module=shrink[1])
    path = folder / "manifest.json"
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
    return sha256(path)


def outputs(out, cache):
    # Keep APK signatures, graphs and diagnostics. Exclude the engine's bookkeeping.
    skip = {"state.json", "worker.log", "worker.pid", "program.log", "program.pid", "apk-state", "ic", "why.json"}
    places = [out, *(cache / n for n in ("dex", "synthetics", "desugaring", "desugared"))]
    return {str(f.relative_to(out.parent if p == out else cache.parent)): sha256(f) for p in places for f in p.rglob("*")
            if f.is_file() and not skip.intersection(f.relative_to(p).parts)}


def build(project, folder, args, program=None, pin="", shrink=None):
    out, cache = folder / "out", folder / "store"
    cache.mkdir(parents=True)
    downloads = store() / "files"
    downloads.mkdir(parents=True, exist_ok=True)
    (cache / "files").symlink_to(downloads)
    env = dict(os.environ, TANDOOR_NATIVE="off", TANDOOR_NATIVE_R8="off",
               TANDOOR_CACHE="off", TANDOOR_STORE=str(cache), TANDOOR_OUT=str(out))
    var = "TANDOOR_NATIVE_R8" if shrink else "TANDOOR_NATIVE"
    env[var], env[var + "_SHA256"] = str(program or "off"), pin
    cmd = [env["TANDOOR"], "build", *args, "--variant", shrink[0] if shrink else "debug", "--once", "--locked", "--json"]
    result = subprocess.run(cmd, cwd=project, env=env, capture_output=True, timeout=1800)
    if result.returncode:
        raise RuntimeError("locked build failed")
    report = json.loads(result.stdout)
    files = outputs(out, cache)
    if not report["ok"] or not any(f.endswith(".apk") for f in files):
        raise RuntimeError("no APK")
    if shrink:
        if not all(any(f.endswith(suffix) for f in files) for suffix in ("/r8/r8.json", "/r8/mapping.txt", ".dex")):
            raise RuntimeError("incomplete shrink outputs")
        files["signed"] = report["signed"]
    files["warnings"] = report["warnings"]
    shutil.rmtree(folder)
    return files, report.get("nativeR8" if shrink else "nativeD8", {})


def used(stats):
    if not stats.get("completed") or stats.get("fallback", True):
        raise RuntimeError("native worker did not complete all its requests")


def differences(one, two):
    """Only counts and fixed labels may escape the build machine."""
    def kind(path):
        if path == "warnings":
            return path
        name = Path(path)
        if name.name in ("dex-graph", "r8.json", "d8.json", "resources.txt", "names"):
            return name.name
        if name.suffix in (".apk", ".dex", ".jar", ".class", ".xml", ".txt", ".json", ".globals"):
            return name.suffix
        return "other"

    changed = [k for k in one.keys() | two.keys() if one.get(k) != two.get(k)]
    return dict(kinds=dict(Counter(map(kind, changed))), removed=len(one.keys() - two.keys()),
                added=len(two.keys() - one.keys()), warnings=[len(row.get("warnings") or []) for row in (one, two)])


def compare_shrink(reference, control, candidate):
    # As in tests/r8_jit.py, accept only an existing debug log which already
    # varies between JVM controls. No report may disappear or be rewritten.
    if reference.keys() != control.keys() or reference.keys() != candidate.keys():
        raise RuntimeError("different shrink file set")
    logs = {str(Path(path).with_name("resources.txt")) for path in reference if path.endswith("/r8/r8.json")}
    for path in reference:
        if reference[path] == control[path] == candidate[path]:
            continue
        if path in logs and reference[path] != control[path]:
            continue
        raise RuntimeError(f"shrink outputs or warnings differ {differences(control, candidate)}")


def check(project, folder, args, pin, shrink=None):
    with tempfile.TemporaryDirectory(prefix="check-d8-") as tmp:
        # Generated sources can record their absolute paths.
        here = Path(tmp) / "build"
        usual, _ = build(project, here, args, shrink=shrink)
        made, stats = build(project, here, args, folder, pin, shrink)
        used(stats)
        if shrink:
            control, _ = build(project, here, args, shrink=shrink)
            compare_shrink(usual, control, made)
            return stats["diagnostics"]
        if made != usual:
            raise RuntimeError(f"debug outputs or warnings differ {differences(usual, made)}")
        print(f"Matched {len(made) - 1} files and warnings, {stats['completed']} native requests.")


def make(project, destination, args, shrink=None):
    tool = "r8" if shrink else "d8"
    graal = Path(os.environ["GRAALVM_HOME"]).resolve()
    if destination.exists():
        raise ValueError("choose a new directory")
    with tempfile.TemporaryDirectory(prefix="d8-", dir=destination.parent) as temp:
        tmp = Path(temp)
        (tmp / "classes").mkdir()
        cp = compile_classes(project, tmp / "classes", shrink)
        config, profiles = tmp / "config", tmp / "profiles"
        config.mkdir()
        profiles.mkdir()

        def train(name, command, pattern):
            # Keep the child alive after Tandoor closes the launcher so it can flush the profile at EOF.
            wrapper = tmp / name
            wrapper.mkdir()
            path = wrapper / tool
            marker = shlex.quote(str(wrapper / "done"))
            path.write_text(f"#!/bin/sh\n( {command} && touch {marker} )\nexit $?\n")
            path.chmod(0o700)
            _, stats = build(project, tmp / "build", args, wrapper, manifest(project, wrapper, shrink, stage=name), shrink)
            used(stats)
            end = time.monotonic() + 300
            while time.monotonic() < end:
                if (wrapper / "done").exists():
                    files = list(tmp.glob(pattern))
                    if files and all(f.stat().st_size for f in files):
                        return ",".join(str(f.parent if name == "trace" else f) for f in files)
                    break
                time.sleep(1)
            raise RuntimeError(f"missing or incomplete {name} data")

        q = shlex.quote
        trace = (f'{q(str(graal / "bin/java"))} {q("-agentlib:native-image-agent=config-output-dir=" + str(config))} '
                 f'-XX:+IgnoreUnrecognizedVMOptions "$@" -cp {q(cp)} tandoor.Native')
        configs = train("trace", trace, "config/reachability-metadata.json")
        extra_metadata = {}
        if shrink:
            from native_r8 import records
            records_dir = tmp / "records"
            records_dir.mkdir()
            metadata = records(on_disk(project, "d8"))
            metadata["resources"] = [{"glob": "META-INF/services/javax.xml.stream.XMLInputFactory"}]
            path = records_dir / "reachability-metadata.json"
            path.write_text(json.dumps(metadata))
            configs += "," + str(records_dir)
            extra_metadata["records"] = sha256(path)
        flags = ["--no-fallback", "-H:+UnlockExperimentalVMOptions", "-H:IncludeResources=(?!.*\\.class$).*",
                 "--exact-reachability-metadata", "-march=x86-64-v3", "--gc=G1"]

        def image(out, *extra):
            subprocess.run([graal / "bin/native-image", "-cp", cp, *flags, f"-H:ConfigurationFileDirectories={configs}",
                            *extra, "-o", out, "tandoor.Native"], cwd=tmp, check=True, timeout=2700)

        image(tmp / "instrumented", "--pgo-instrument")
        train_cmd = f'{q(str(tmp / "instrumented"))} "$@" {q("-XX:ProfilesDumpFile=" + str(profiles / "training.iprof"))}'
        profile = train("train", train_cmd, "profiles/*.iprof")
        final = tmp / "checked"
        final.mkdir()
        image(final / tool, "-O3", f"--pgo={profile}")
        provenance = dict(**extra_metadata, graal=sha256(graal / "release"), jdk=sha256(Path(os.environ["JAVA_HOME"]) / "release"),
                       flags=[*flags, "-O3"], profile=sha256(profile),
                       metadata=sha256(config / "reachability-metadata.json"))
        pin = manifest(project, final, shrink, **provenance, **({"stage": "check"} if shrink else {}))
        diagnostics = check(project, final, args, pin, shrink)
        if shrink:
            # A future request with different diagnostics must run again on the JVM.
            pin = manifest(project, final, shrink, **provenance, diagnostics=diagnostics)
        final.rename(destination)
        var = "TANDOOR_NATIVE_R8" if shrink else "TANDOOR_NATIVE"
        print(f"{var}={q(str(destination))}\n{var}_SHA256={pin}")


if __name__ == "__main__":
    action, root, *rest = sys.argv[1:]
    project = Path(root).resolve()
    if action == "key-r8":
        variant, module = rest
        print(key(project, (variant, module)))
    elif action in ("make-r8", "check-r8"):
        out, variant, module = rest
        if action == "make-r8":
            make(project, Path(out).resolve(), [module], (variant, module))
        else:
            check(project, Path(out).resolve(), [module], os.environ["TANDOOR_NATIVE_R8_SHA256"], (variant, module))
    elif action == "key":
        print(key(project))
    elif action == "make":
        make(project, Path(rest[0]).resolve(), rest[1:])
    elif action == "check":
        check(project, Path(rest[0]).resolve(), rest[1:], os.environ["TANDOOR_NATIVE_SHA256"])
    else:
        sys.exit(__doc__)
