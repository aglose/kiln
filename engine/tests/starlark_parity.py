"""Import a real Bazel or Buck2 target, build the copy and compare every class with the original JARs.

Run at the workspace root (Bazel) or the root of the owning cell (Buck2):

    python3 starlark_parity.py ENGINE --bazel //package:target NEW_DIR [more import options]

TANDOOR_JAVA_HOME picks the JDK for Tandoor alone. Use the version that the original compiles with, because javac's output
changes between versions. Exits with 1 when a class is missing, added or different in more than debug data.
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


def original_jars(tool, labels):
    if tool == "--buck2":
        result = run(["buck2", "build", *labels, "--show-full-output"])
        jars = [line.split(" ", 1)[1] for line in result.stdout.splitlines() if line.endswith(".jar")]
    else:
        result = run(["bazel", "build", *labels])
        files = run(["bazel", "cquery", f"set({' '.join(labels)})", "--output=files"]).stdout.split()
        root = Path(run(["bazel", "info", "execution_root"]).stdout.strip())
        jars = [root / f for f in files if f.endswith(".jar") and not f.endswith("-src.jar")]
        # An annotation processor is also listed for the configuration of the target, where nothing builds it.
        jars = [jar for jar in jars if jar.exists()]
    if result.returncode:
        sys.exit("the original does not build here, so there is nothing to compare with")
    return jars


def classes(jars):
    found = {}
    for jar in jars:
        with ZipFile(jar) as archive:
            found.update({n: archive.read(n) for n in archive.namelist() if n.endswith(".class")})
    return found


def built(output, wanted):
    """Class files of all modules. The folder above a package differs, so the original names say where a name starts."""
    found, extra = {}, []
    base = output / ".tandoor/main"
    for file in base.rglob("*.class"):
        parts = file.relative_to(base).parts
        name = next(("/".join(parts[i:]) for i in range(len(parts)) if "/".join(parts[i:]) in wanted), None)
        if name:
            found[name] = file.read_bytes()
        else:
            extra.append("/".join(parts))
    return found, extra


def code(files):
    """Members and instructions without the numbers of the constant pool, which every attribute shifts."""
    with TemporaryDirectory() as folder:
        def one(item):
            index, data = item
            path = Path(folder, f"{index}.class")
            path.write_bytes(data)
            text = run(["javap", "-p", "-s", "-c", path]).stdout
            return re.sub(r"#\d+(,\s+\d+)?\s*", "# ", text)
        with ThreadPoolExecutor(4) as pool:
            return list(pool.map(one, enumerate(files)))


def main():
    engine, tool, target, output, *options = sys.argv[1:]
    engine, output = Path(engine).resolve(), Path(output).resolve()
    report = engine_json([engine, "import", tool, target, "--output", output, *options])
    try:
        engine_json([engine, "build", report["module"], "--locked"], output)
    finally:
        run([engine, "stop"], output)
    theirs = classes(original_jars(tool, list(report["modules"])))
    ours, extra = built(output, theirs)
    changed = [n for n in theirs if n in ours and theirs[n] != ours[n]]
    pairs = zip(changed, code([theirs[n] for n in changed]), code([ours[n] for n in changed]))
    different = [n for n, a, b in pairs if a != b]
    missing = sorted(set(theirs) - set(ours))
    libraries = report["libraries"]
    print(json.dumps({
        "target": target, "modules": len(report["modules"]), "files": report["files"], "classes": len(theirs),
        "sameBytes": len(ours) - len(changed), "sameCode": len(changed) - len(different),
        "different": different, "missing": missing, "extra": extra, "libraries": libraries,
    }, indent=2))
    return bool(different or missing or extra or libraries["differentChecksum"] or libraries["differentVersion"])


if __name__ == "__main__":
    sys.exit(main())
