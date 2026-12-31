"""Import a real Bazel or Buck2 target, build the copy and compare the JAR of every module with the original one.

Run at the workspace root (Bazel) or the root of the owning cell (Buck2):

    python3 starlark_parity.py ENGINE --bazel //package:target NEW_DIR [more import options]

For JVM libraries. TANDOOR_JAVA_HOME picks the JDK for Tandoor alone. Use the version that the original compiles with,
because javac's output changes between versions.

"sameBytes" classes are identical files. "sameCode" classes differ only in the order of the constant pool, in debug data
or in MethodParameters, which Bazel asks for with -parameters. Everything else that `javap -v` shows has to match: code,
constants, annotations, signatures, flags and the class file version. Resources have to match byte for byte, and manifests
except for the lines that each tool writes about itself.

Exits with 1 when anything is missing, added or different, or when there is nothing to compare.
"""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
from struct import unpack_from
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile

# Data for debuggers and -parameters. Each is a heading with more deeply indented lines below it.
IGNORED = re.compile(r"\s*(LineNumberTable|LocalVariableTable|LocalVariableTypeTable|MethodParameters):|SourceFile: ")
HEADER = re.compile(r"Classfile |  Last modified |  SHA-256 |  MD5 |  Compiled from |  this_class:|  super_class:")
# Instructions and attributes that name an entry of the constant pool, with its value after `//`.
INDEXED = re.compile(r"\s+\d+: [a-z]\w* |\s*(Signature|EnclosingMethod): #|\s+([a-z]+ )*#\d+(= #\d+)?( of #\d+)?;")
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


def plain(text, data):
    """`javap -v` without the numbers of the constant pool. The values that they stand for are printed beside them.

    Only the places where javap prints such a number change. Constants and annotations can hold text like "#12" themselves."""
    strings, descriptors, fields = constants(data)
    lines, skipped, pool = [], None, False
    # Not splitlines: a string can hold other characters that end a line.
    for line in text.split("\n"):
        depth = len(line) - len(line.lstrip(" "))
        if pool:
            pool = line != "{"
            continue
        if skipped is not None and depth > skipped:
            continue
        skipped = depth if IGNORED.match(line) else None
        if skipped is not None or HEADER.match(line):
            continue
        if line == "Constant pool:":
            pool = True
            continue
        lines.append(line)
    # A call site names its entry in this table by position. Put the entry there, so that the order does not count.
    table = {}
    if "BootstrapMethods:" in lines:
        start = end = lines.index("BootstrapMethods:") + 1
        while end < len(lines) and lines[end].startswith("  "):
            entry = re.match(r"  (\d+): #\d+ (.*)", lines[end])
            if entry:
                last = entry[1]
                table[last] = entry[2]
            elif (arg := re.match(r"\s+#(\d+)(?: |$)", lines[end])) and int(arg[1]) in strings:
                table[last] += f"\nString {strings[int(arg[1])]!r}"
            else:
                table[last] += "\n" + re.sub(r"^\s+#\d+ ", "", lines[end])
            end += 1
        del lines[start - 1:end]
    out = []
    for line in lines:
        value, comment, meaning = line.partition(" // ")
        if comment and INDEXED.match(line):
            if load := re.match(r"\s+\d+: ldc(?:_w)?\s+#(\d+)", value):
                if int(load[1]) in strings:
                    meaning = f"String {strings[int(load[1])]!r}"
            elif enclosing := re.match(r"EnclosingMethod: #\d+\.#([1-9]\d*)", value):
                meaning += f":{descriptors[int(enclosing[1])]!r}"
            value = " ".join(re.sub(r"#\d+", "#", value).split())
            meaning = re.sub(r"^((?:Invoke)?Dynamic) #(\d+):", lambda m: f"{m[1]} {table.get(m[2], m[2])}:", meaning)
            line = value + comment + meaning
        elif re.match(r"\s+\d+: #\d+\(|\s+default_value: ", line):
            line = re.sub(r"#\d+", "#", line)
        elif line.startswith("  interfaces: "):
            line = re.sub(r"attributes: \d+", "", line)
        out.append(line)
    return "\n".join(out), sorted(strings.values()), fields


def manifest(jars):
    """What the main part of the manifests says, without what each tool writes about itself."""
    found = {}
    for jar in jars:
        with ZipFile(jar) as archive:
            if "META-INF/MANIFEST.MF" in archive.namelist():
                text = archive.read("META-INF/MANIFEST.MF").decode().replace("\r\n", "\n").replace("\n ", "")
                found.update(line.split(": ", 1) for line in text.split("\n\n")[0].split("\n") if ": " in line)
    return {k: v for k, v in found.items() if k not in ("Manifest-Version", "Created-By", "Target-Label", "Injecting-Rule-Kind")}


def constants(data):
    """Resolve what javap omits at use sites: trailing spaces in strings and the enclosing method descriptor."""
    wide = {3: 4, 4: 4, 5: 8, 6: 8, 7: 2, 8: 2, 9: 4, 10: 4, 11: 4, 12: 4, 15: 3, 16: 2, 17: 4, 18: 4, 19: 2, 20: 2}
    count, at, index = int.from_bytes(data[8:10], "big"), 10, 1
    text, used, descriptors = {}, {}, {}
    while index < count:
        tag = data[at]
        value = int.from_bytes(data[at + 1:at + 3], "big")
        if tag == 1:
            text[index] = data[at + 3:at + 3 + value]
            at += 3 + value
        else:
            if tag == 8:
                used[index] = value
            elif tag == 12:  # CONSTANT_NameAndType
                descriptors[index] = int.from_bytes(data[at + 3:at + 5], "big")
            at += 1 + wide[tag]
        index += 2 if tag in (5, 6) else 1
    strings = {key: text[i] for key, i in used.items()}
    # ConstantValue lines omit the pool index. Bind the value to its field directly from the class file.
    fields = {}
    at += 8 + 2 * unpack_from(">H", data, at + 6)[0]  # flags, this, super, interfaces
    count, = unpack_from(">H", data, at)
    at += 2
    for _ in range(count):
        _, name, descriptor, attributes = unpack_from(">HHHH", data, at)
        at += 8
        for _ in range(attributes):
            key, size = unpack_from(">HI", data, at)
            at += 6
            if text[key] == b"ConstantValue":
                value, = unpack_from(">H", data, at)
                if value in strings:
                    fields[text[name], text[descriptor]] = strings[value]
            at += size
    return strings, {key: text[i] for key, i in descriptors.items()}, fields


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
            texts = re.split(r"(?m)^(?=Classfile )", result.stdout)[1:]
            batch = files[start:start + BATCH]
            if len(texts) != len(batch):
                sys.exit("javap left out a class")
            return list(map(plain, texts, batch))
        with ThreadPoolExecutor(4) as pool:
            return [t for part in pool.map(some, range(0, len(paths), BATCH)) for t in part]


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
        if manifest(originals.get(label, [])) != manifest([jar] if jar.exists() else []):
            different.append(f"{label} META-INF/MANIFEST.MF")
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
    odd = [k for k in ("differentChecksum", "differentVersion", "added", "notUsed", "conflicts") if libraries[k]]
    return bool(different or missing or extra or odd)


if __name__ == "__main__":
    sys.exit(main())
