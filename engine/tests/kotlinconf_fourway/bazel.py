"""Prepare a standalone Bazel workspace with the same locked Kotlin compiler as Tandoor."""
import json
import os
from pathlib import Path
import shutil
import subprocess


HERE = Path(__file__).resolve().parent


def prepare(root: Path, env: dict):
    root = root.resolve()
    home = Path(env["JAVA_HOME"])
    (root / ".bazelversion").write_text("9.4.0\n")
    (root / "MODULE.bazel").write_text('module(name = "kotlinconf_core")\n')
    (root / ".bazelignore").write_text(".bazel-base\n")
    shutil.copyfile(HERE / "bazel.bzl", root / "core.bzl")
    # Compile only the protocol adapter outside the timed builds.
    jars = sorted((root / "tools/compiler").glob("*.jar"))
    subprocess.run([str(home / "bin/javac"), "-J-XX:ActiveProcessorCount=2", "-proc:none",
                    "-classpath", os.pathsep.join(map(str, jars)), "-d", "worker",
                    str(HERE / "bazel_worker.java")], cwd=root, env=env, check=True)
    (root / "BUILD.bazel").write_text(f'''load(":core.bzl", "core")
core(
    name = "core",
    srcs = glob(["src/**/*.kt"]),
    deps = glob(["tools/deps/*.jar"]),
    compiler = glob(["tools/compiler/*.jar"]),
    plugins = glob(["tools/plugin/*.jar"]),
    worker = "worker/BazelWorker.class",
    java_home = {json.dumps(str(home))},
)
''')
    bazel = [env["BAZEL"], "--ignore_all_rc_files", f"--output_base={root / '.bazel-base'}",
             "--host_jvm_args=-XX:ActiveProcessorCount=2"]
    build = bazel + ["build", "--jobs=2", "--strategy=KotlinCore=worker",
                     "--worker_max_instances=KotlinCore=1", "//:core"]
    return build, root / "bazel-bin/core.jar", bazel + ["shutdown"]
