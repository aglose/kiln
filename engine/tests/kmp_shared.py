#!/usr/bin/env python3
"""Time fresh commonMain Compose edits and verify the resulting JVM and Android archives."""
import argparse
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
import time
from zipfile import ZipFile

from kmp import TANDOOR, write
from kmp_incremental import COMMON, GRAPH


BANNER = '''package sample
import androidx.compose.runtime.Composable

@Composable
fun Banner(item: Item, prefix: String = label(), render: @Composable (String) -> Unit) {
    Panel(item) { title -> render(prefix + "revision-000" + title) }
}
'''


def fixture(root, files, *, metro=True):
    write(root, "tandoor.xdl", 'project { name "sharedEdit", tools { kotlin "2.5.0" } }')
    config = '''kmpLibrary {
  jvm { java 21 }
  android { namespace "sample.shared", compileSdk 36, minSdk 28 }
  kotlin {
    compilerArguments [
      "-Xexpect-actual-classes",
      "-Xcompiler-plugin-order=org.jetbrains.kotlinx.serialization>androidx.compose.compiler.plugins.kotlin",
    ]
  }
  serialization {}
  compose {}
  metro { version "1.6.1" }
  commonMain {
    implementation [
      "org.jetbrains.compose.runtime:runtime:1.13.0",
      "org.jetbrains.kotlinx:kotlinx-serialization-core:1.12.0",
    ]
  }
}'''
    graph = GRAPH
    if not metro:
        config = config.replace('  metro { version "1.6.1" }\n', '')
        graph = 'package sample\n@kotlinx.serialization.Serializable data class Item(val name: String)\n'
    write(root, "shared/tandoor.xdl", config)
    common = root / "shared/src/commonMain/kotlin"
    write(common, "Graph.kt", graph)
    write(common, "Common.kt", COMMON + '''
@Composable
inline fun Panel(item: Item, content: @Composable (String) -> Unit) {
    content(heading() + item.name)
}
''')
    for i in range(files):
        write(common, f"Screen{i}.kt", f'''package sample
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember

@Composable
fun Screen{i}(name: String, render: @Composable (String) -> Unit) {{
    val item = remember(name) {{ Item(name) }}
    Banner(item) {{ text -> render("Screen {i} $text") }}
}}
''')
    for target in ("jvm", "android"):
        write(root, f"shared/src/{target}Main/kotlin/Platform.kt", f'''package sample
@androidx.compose.runtime.Composable actual fun heading() = "hello"
actual fun platform() = "{target}"
''')
    return write(common, "Banner.kt", BANNER)


def digest(archive, target, marker):
    jar = archive
    if target == "android":
        with ZipFile(archive) as aar:
            jar = BytesIO(aar.read("classes.jar"))
    with ZipFile(jar) as classes:
        assert "sample/Item$$serializer.class" in classes.namelist()
        assert any("MetroFactory" in name for name in classes.namelist())
        assert target.encode() in classes.read("sample/PlatformKt.class")
        assert b"androidx/compose/runtime/Composer" in classes.read("sample/Screen0Kt.class")
        # A parallel Kotlin 2.5.0 backend can report success and emit a
        # 67-byte CommonKt facade without either method or Kotlin metadata.
        facade = classes.read("sample/CommonKt.class")
        assert all(symbol in facade for symbol in (b"label", b"Panel", b"Lkotlin/Metadata;")), len(facade)
        assert marker.encode() in classes.read("sample/BannerKt.class"), marker
    return hashlib.sha256(archive.read_bytes()).hexdigest()


def run(root, binary, label, target, args):
    source = fixture(root, args.files)
    subprocess.run([binary, "lock"], cwd=root, check=True)

    def build(index, phase):
        marker = f"revision-{index:03d}"
        source.write_text(BANNER.replace("revision-000", marker))
        command = [binary, "build", ":shared", "--target", target, "--locked", "--json"]
        if phase != "initial":
            command.append("--offline")
        start = time.monotonic()
        # Compare the normal build with a single-thread, empty-output build.
        env = dict(os.environ, TANDOOR_THREADS="1" if phase in ("clean", "serial") else "2")
        proc = subprocess.run(command, cwd=root, env=env, text=True, stdout=subprocess.PIPE)
        elapsed = time.monotonic() - start
        assert proc.returncode == 0, proc.stdout
        report = json.loads(proc.stdout)
        steps = [s for s in report["steps"] if s["step"].endswith(" kotlin")]
        archive = Path(report["jar" if target == "jvm" else "aar"])
        sha = digest(archive, target, marker)
        state, = (root / ".tandoor").glob("*/state.json")
        outputs = json.loads(state.read_text())["outs"]
        snapshot, = [Path(v["snap"]) for name, v in outputs.items() if name.endswith(" kotlin")]
        snap_sha = hashlib.sha256(snapshot.read_bytes()).hexdigest()
        assert snapshot.name == snap_sha[:32] + ".snap", snapshot
        if phase == "serial":
            assert not steps, f"Changing only Tandoor's thread budget recompiled Kotlin: {steps}"
            return dict(sha256=sha, snapshot_sha256=snap_sha)
        step, = steps
        assert not step["why"].startswith("restored"), step
        print(f"{label} {target} {phase} {marker} {elapsed:.3f}s total "
              f'{step["seconds"]:.3f}s Kotlin  {step["why"]}  sha256={sha}', flush=True)
        return dict(phase=phase, edit=index, seconds=elapsed, kotlin_seconds=step["seconds"],
                    why=step["why"], sha256=sha, snapshot_sha256=snap_sha)

    samples = [build(0, "initial"), build(1, "warmup")]
    for i in range(2, args.rounds + 2):
        samples.append(build(i, "edit"))
    assert len({row["sha256"] for row in samples}) == len(samples), "repeated archive on a fresh edit"
    if args.check_backend and label == "candidate":
        # The scheduling budget must not change Kotlin's backend arguments.
        subprocess.run([binary, "stop"], cwd=root, check=True)
        serial = build(samples[-1]["edit"], "serial")
        for key in ("sha256", "snapshot_sha256"):
            assert serial[key] == samples[-1][key], serial
    # Check every timed edit after measurement. A new server has no edit history,
    # and each clean compilation sees an empty output tree and a unique revision.
    for row in samples[2:]:
        subprocess.run([binary, "stop"], cwd=root, check=True)
        shutil.rmtree(root / ".tandoor")
        clean = build(row["edit"], "clean")
        for key in ("sha256", "snapshot_sha256"):
            assert row[key] == clean[key], (target, row, clean)
        row["clean_sha256"] = clean["sha256"]
    cli = median(s["seconds"] for s in samples[2:])
    kotlin = median(s["kotlin_seconds"] for s in samples[2:])
    print(f"{label} {target} median of {args.rounds} edits {cli:.3f}s total "
          f"{kotlin:.3f}s Kotlin, all clean comparisons passed")
    return samples


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=["jvm", "android"])
    parser.add_argument("--baseline", type=Path, help="also run this Tandoor binary and compare every archive")
    parser.add_argument("--files", type=int, default=64, help="number of Compose screen sources")
    parser.add_argument("--rounds", type=int, default=3, help="fresh edits after one warmup")
    parser.add_argument("--check-backend", action="store_true", help="check compiler settings across thread budgets")
    parser.add_argument("--out", type=Path, help="write raw timings and archive hashes as JSON")
    args = parser.parse_args()
    if args.files < 1 or args.rounds < 1:
        parser.error("--files and --rounds must be positive")
    if args.check_backend and args.files < 64:
        parser.error("use at least 64 screens to cover the former parallel backend threshold")
    os.environ["TANDOOR_CACHE"] = "off"
    for name in ("TANDOOR_OUT", "CI", "TANDOOR_REMOTE_CACHE_URL"):
        os.environ.pop(name, None)
    bins = {"baseline": args.baseline.resolve(strict=True)} if args.baseline else {}
    bins["candidate"] = Path(shutil.which(TANDOOR) or TANDOOR).resolve(strict=True)
    results = {}
    for target in ([args.target] if args.target else ["jvm", "android"]):
        runs = results[target] = {}
        for label, binary in bins.items():
            with TemporaryDirectory(prefix="tandoor-shared-") as tmp:
                root = Path(tmp).resolve()
                try:
                    runs[label] = run(root, binary, label, target, args)
                finally:
                    subprocess.run([binary, "stop"], cwd=root, check=True)
        if args.baseline:
            for before, after in zip(runs["baseline"], runs["candidate"]):
                for key in ("sha256", "snapshot_sha256"):
                    assert before[key] == after[key], (target, before, after)
            print(f"{target} all baseline and candidate archives match")
    if args.out:
        hashes = {label: hashlib.sha256(path.read_bytes()).hexdigest() for label, path in bins.items()}
        args.out.write_text(json.dumps(dict(files=args.files, binaries=hashes, runs=results), indent=2) + "\n")
