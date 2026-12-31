"""Exercise the other verified compiler/Metro pair and both sides of the sharing guard."""
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

import metro_edits
from cold_kotlin import digest


def run(root, name, threads):
    binary = Path(os.environ["RUNNER_TEMP"]) / "engine" / name
    shutil.rmtree(root / ".tandoor", ignore_errors=True)
    env = dict(os.environ, TANDOOR_THREADS=str(threads), TANDOOR_CACHE="off", TANDOOR_HEAP="6g",
               TANDOOR_JAVA_OPTIONS="-Xlog:class+load=info:file=.tandoor/compiler-%p.log")
    proc = subprocess.run([binary, "build", "--once", "--json"], env=env, cwd=root, stdout=subprocess.PIPE)
    if proc.returncode:
        raise RuntimeError(proc.stdout[-1500:])
    data = json.loads(proc.stdout)
    folder = root / ".tandoor"
    count = sum(f.read_bytes().count(b"org.jetbrains.kotlin.cli.jvm.K2JVMCompiler source:") for f in folder.glob("compiler-*.log"))
    result = digest([p for p in folder.rglob("*") if p.suffix in (".class", ".kotlin_module", ".dex", ".apk")], folder)
    print(name, threads, "threads", count, "compiler loads", result)
    return count, (result, data["warnings"])


with TemporaryDirectory() as directory:
    root = Path(directory)
    graph = metro_edits.project(root, 8)
    metro_edits.edit(root, graph, "0", "0", "Int", "Clock", 0)
    core = root / "core/tandoor.xdl"
    core.write_text(core.read_text().replace('  namespace', '  dependencies { implementation [:projects.plain] }\n  namespace'))
    plain = root / "plain/tandoor.xdl"
    metro_edits.write(plain, 'androidLibrary { namespace "demo.plain" }')
    file = root / "plain/src/main/kotlin/Plain.kt"
    metro_edits.write(file, "package demo.plain\nclass Plain\n")
    n, reference = run(root, "main", 4)
    assert n == 2
    assert run(root, "tandoor", 4) == (n, reference)
    file.write_text(file.read_text() + "//" + ("x" * 270000) + "\n")
    n, reference = run(root, "main", 4)
    assert n == 2
    assert run(root, "tandoor", 2) == (n, reference)
    assert run(root, "tandoor", 4) == (1, reference)
    plain.write_text('''androidLibrary {
  namespace "demo.plain"
  compilerPlugins [{
    id "org.jetbrains.kotlin.allopen",
    dep "org.jetbrains.kotlin:kotlin-allopen-compiler-plugin-embeddable:2.4.21",
    options ["annotation=demo.plain.Open"]
  }]
}''')
    file.write_text(file.read_text().replace("class Plain", "annotation class Open\n@Open class Plain"))
    n, reference = run(root, "main", 4)
    assert n >= 2
    assert run(root, "tandoor", 4) == (n, reference)
