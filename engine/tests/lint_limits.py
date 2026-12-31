"""Hosted-only functional check of actual cgroup limits on a synthetic project."""
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

import lint_keep

assert os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
with TemporaryDirectory() as temp:
    root = Path(temp).resolve() / "fixture"
    lint_keep.fixture(root)
    subprocess.run(["tandoor", "lint", "--json", "--once"], cwd=root, env=lint_keep.ENV, stdout=subprocess.DEVNULL, check=True)
    lock = (root / "tandoor.lock").read_bytes()
    reference = None
    base = {k: os.environ[k] for k in ('PATH', 'HOME', 'JAVA_HOME', 'ANDROID_HOME', 'TANDOOR_CMDLINE_TOOLS')}
    for cpus, memory, opt in [(4, 16, "-XX:-UseTransparentHugePages"), (2, 16, ""), (4, 8, ""), (2, 8, ""), (4, 16, "")]:
        env = dict(base, LANG="C.UTF-8", TANDOOR_CACHE="off", LINT_OPTS="-XX:+PrintCommandLineFlags " + opt)
        folder = root / ".tandoor"
        shutil.rmtree(folder)
        command = ["sudo", "systemd-run", "--scope", "--quiet", f"--uid={os.getuid()}", f"--gid={os.getgid()}",
                   "-p", f"CPUQuota={cpus*100}%", "-p", f"MemoryMax={memory}G", "-p", "MemorySwapMax=0",
                   "env", "-i", *(f"{k}={v}" for k, v in env.items()), *lint_keep.COMMAND]
        out = subprocess.check_output(command, cwd=root)
        report = json.loads(out)
        assert report["ok"] and not report["reused"] and len(report['reports']) == len(lint_keep.ALL)
        flags = (folder/"debug/lint-jobs.log").read_text().split()
        assert "-XX:+PrintCommandLineFlags" in flags
        pages = "-XX:+UseTransparentHugePages" in flags
        heap = next(int(s.split("=")[1]) // 1024**2 for s in flags if s.startswith("-XX:MaxHeapSize="))
        files = {p: sha256(p.read_bytes()).digest() for pattern in ("*.class", "lint/results.*", "lint/arguments.code", "lint/arguments.text", "*baseline*.xml")
                 for p in folder.rglob(pattern)}
        assert lock == (root/"tandoor.lock").read_bytes()
        proof = (out, files)
        reference = reference or proof
        print(cpus, memory, opt or "default", "heap MiB", heap, "THP", pages, "files", len(files), "identical", reference == proof)
        assert reference == proof
        assert pages == (cpus == 4 and memory == 16 and not opt)
        assert heap == (4096 if cpus == 4 and memory == 16 else 3072)
