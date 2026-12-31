"""Import a real Bazel or Buck2 target, build the copy and compare the JAR of every module with the original one.

Run at the workspace root (Bazel) or the root of the owning cell (Buck2):

    python3 starlark_parity.py ENGINE --bazel //package:target NEW_DIR [more import options]

For JVM libraries. TANDOOR_JAVA_HOME picks the JDK for Tandoor alone. Use the version that the original compiles with,
because javac's output changes between versions.

"sameBytes" classes are identical files. "sameCode" classes differ only in the order of the constant pool, in debug data
or in MethodParameters, which Bazel asks for with -parameters. Everything else that `javap -v` shows has to match: code,
constants, annotations, signatures, flags and the class file version. Resources have to match byte for byte.

Exits with 1 when anything is missing, added or different, or when there is nothing to compare.
"""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile

# Data for debuggers and -parameters. Each is a heading with more deeply indented lines below it.
IGNORED = re.compile(r"\s*(LineNumberTable|LocalVariableTable|LocalVariableTypeTable|MethodParameters):|SourceFile: ")
BATCH = 100


def run(args, cwd=None, env=None):
    return subprocess.run([str(a) for a in args], cwd=cwd, env=env, text=True, stdout=subprocess.PIPE)


def engine_json(args, cwd=None):
    env = dict(os.environ, CI="true")
    env["JAVA_HOME"] = os.environ.get("TANDOOR_JAVA_HOME", env.get("JAVA_HOME", ""))
    result = run([*args, "--json"], cwd, {k: v for k, v in env.items() if v})
    report = json.loads(result.stdout)
    if not report["ok"]:
        sys.exit(f"{' '.join(map(str, args))}\n{json.dumps(report, indent=2)}")
    return report


def original_jars(tool, labels, options):
    """The JAR of each label, built with the flags that the import was given for its queries."""
    flags = [o.split("=", 1)[1] for o in options if o.startswith("--query-arg=")]
    if tool == "--buck2":
        result = run(["buck2", "build", *flags, *labels, "--show-full-output"])
        rows = [line.partition(" ")[::2] for line in result.stdout.splitlines()]
        rows = [("//" + label.split("//", 1)[1], path) for label, path in rows if "//" in label]
        root = Path()
    else:
        result = run(["bazel", "build", *flags, *labels])
        show = r"'\n'.join([str(target.label).lstrip('@') + ' ' + f.path for f in target.files.to_list()])"
        listed = run(["bazel", "cquery", *flags, f"set({' '.join(labels)})", "--output=starlark", f"--starlark:expr={show}"])
        rows = [line.partition(" ")[::2] for line in listed.stdout.splitlines()]
        root = Path(run(["bazel", "info", *flags, "execution_root"]).stdout.strip())
    if result.returncode:
        sys.exit("the original does not build here, so there is nothing to compare with")
    jars = {}
    for label, path in rows:
        # An annotation processor is also listed for the configuration of the target, where nothing builds it.
        if path.endswith(".jar") and not path.endswith("-src.jar") and (root / path).exists():
            jars.setdefault(label, []).append(root / path)
    return jars


def entries(jars):
    found = {}
    for jar in jars:
        with ZipFile(jar) as archive:
            for name in archive.namelist():
                if not name.endswith("/") and name != "META-INF/MANIFEST.MF":
                    found[name] = archive.read(name)
    return found


def plain(text):
    """`javap -v` without the numbers of the constant pool. The values that they stand for are in the comments."""
    out, skipped, pool = [], None, False
    for line in text.splitlines():
        depth = len(line) - len(line.lstrip())
        if pool:
            pool = line != "{"
            continue
        if skipped is not None and depth > skipped:
            continue
        skipped = depth if IGNORED.match(line) else None
        if skipped is not None or re.match(r"(Classfile |  Last modified |  SHA-256 |  MD5 |  Compiled from )|\s*this_class:|\s*super_class:", line):
            continue
        if line == "Constant pool:":
            pool = True
            continue
        if re.match(r"  interfaces: \d+, fields: ", line):
            line = re.sub(r"attributes: \d+", "", line)
        value, comment, meaning = line.partition(" // ")
        # A string can hold such a number itself, so only what javap adds goes.
        value = re.sub(r"^(\s*)#\d+ ", r"\1", value) if re.match(r"\s*#\d+ \S", value) and not comment else re.sub(r"#\d+", "#", value)
        meaning = re.sub(r"^((?:Invoke)?Dynamic) #\d+:", r"\1 ", meaning)
        out.append(" ".join((value + comment + meaning).split(" ")).rstrip())
    return "\n".join(re.sub(r"\s{2,}", " ", line) for line in out)


def code(files):
    with TemporaryDirectory() as folder:
        paths = []
        for index, data in enumerate(files):
            paths.append(Path(folder, f"{index}.class"))
            paths[-1].write_bytes(data)

        def some(start):
            result = run(["javap", "-p", "-v", *paths[start:start + BATCH]])
            if result.returncode:
                sys.exit("javap cannot read a class. Use a JDK that is at least as new as the class files")
            return re.split(r"(?m)^(?=Classfile )", result.stdout)[1:]
        with ThreadPoolExecutor(4) as pool:
            texts = [plain(t) for part in pool.map(some, range(0, len(paths), BATCH)) for t in part]
    assert len(texts) == len(files), "javap left out a class"
    return texts


def main():
    engine, tool, target, output, *options = sys.argv[1:]
    engine, output = Path(engine).resolve(), Path(output).resolve()
    report = engine_json([engine, "import", tool, target, "--output", output, *options])
    try:
        # Building one module compiles those below it, but only gives itself a JAR.
        for module in report["modules"].values():
            engine_json([engine, "build", module, "--locked"], output)
    finally:
        run([engine, "stop"], output)
    originals = original_jars(tool, list(report["modules"]), options)
    generated = set(report["generated"])
    missing, extra, different, pairs, same, total, resources = [], [], [], [], 0, 0, 0
    for label, module in report["modules"].items():
        folder = module[1:].replace(":", "/")
        jar = output / ".tandoor/main" / folder / f"{folder.rsplit('/', 1)[-1]}.jar"
        theirs = entries(originals.get(label, []))
        ours = entries([jar] if jar.exists() else [])
        for name in ours.keys() - theirs.keys():
            # Bazel names the processor on the command line. The copy has a file for it.
            if f"{folder}/src/main/resources/{name}" not in generated:
                extra.append(f"{label} {name}")
        for name, data in theirs.items():
            total += name.endswith(".class")
            resources += not name.endswith(".class")
            if name not in ours:
                missing.append(f"{label} {name}")
            elif ours[name] == data:
                same += name.endswith(".class")
            elif name.endswith(".class"):
                pairs.append((f"{label} {name}", data, ours[name]))
            else:
                different.append(f"{label} {name}")
    left, right = code([a for _, a, _ in pairs]), code([b for _, _, b in pairs])
    changed = [name for (name, _, _), a, b in zip(pairs, left, right) if a != b]
    different += changed
    libraries = report["libraries"]
    print(json.dumps({
        "target": target, "options": options, "modules": len(report["modules"]), "files": report["files"],
        "classes": total, "sameBytes": same, "sameCode": len(pairs) - len(changed), "resources": resources,
        "different": sorted(different), "missing": sorted(missing), "extra": sorted(extra),
        "libraries": libraries, "notes": report["notes"],
    }, indent=2))
    if not total:
        sys.exit("the original JARs hold no classes, so nothing was compared")
    odd = [k for k in ("differentChecksum", "differentVersion", "added", "notUsed") if libraries[k]]
    return bool(different or missing or extra or odd)


if __name__ == "__main__":
    sys.exit(main())
