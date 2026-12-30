"""Compare locked CI build and host tests with and without compiler reuse."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import time
import xml.etree.ElementTree as ET


def invoke(*args, success=True):
    result = subprocess.run(["tandoor", *args, "--variant", "debug", "--locked", "--json"],
                            cwd=root, env=env, text=True, stdout=subprocess.PIPE)
    report = json.loads(result.stdout)
    assert (result.returncode == 0) == report["ok"] == success, report
    assert (root / "tandoor.lock").read_bytes() == lock
    return report


def outputs(report):
    assert (report["passed"], report["failed"], report["skipped"]) == (2, 0, 0), report
    module, = report["modules"]
    assert not module["same"]
    cases = sorted((case.get("classname"), case.get("name"))
                   for xml in Path(module["xml"]).glob("TEST-*.xml")
                   for case in ET.parse(xml).iter("testcase"))
    assert len(cases) == 2
    files = {str(p.relative_to(out)): hashlib.sha256(p.read_bytes()).hexdigest()
             for p in out.rglob("*") if p.is_file() and p.suffix in {".apk", ".class", ".dex", ".jar"}}
    assert "app/app-debug.apk" in files and any("@test" in path for path in files)
    return files, cases


def check_stopped(starts=1):
    logs = list(root.glob("worker-*.log"))
    assert len(logs) == starts, logs
    for log in logs:
        log.unlink()
    pid = int((out / "worker.pid").read_text())
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return
    raise AssertionError(f"compiler {pid} survived build-test")


with TemporaryDirectory() as directory:
    root = Path(directory).resolve() / "example"
    shutil.copytree(Path(__file__).resolve().parents[1] / "example", root,
                    ignore=shutil.ignore_patterns(".tandoor"))
    lock = (root / "tandoor.lock").read_bytes()
    # Only the compiler gets TANDOOR_JAVA_OPTIONS. HotSpot expands %p once per JVM.
    env = dict(os.environ, CI="true", TANDOOR_CACHE="off", TANDOOR_OUT=str(root / ".tandoor"),
               TANDOOR_JAVA_OPTIONS="-Xlog:gc:file=worker-%p.log")
    out = root / ".tandoor/debug"
    start = time.monotonic()
    invoke("build", ":app", "--once")
    separate = invoke("test", "--again", "--once")
    print("separate", time.monotonic() - start, "seconds")
    check_stopped(2)
    expected = outputs(separate)
    shutil.rmtree(root / ".tandoor")
    start = time.monotonic()
    combined = invoke("build-test", ":app", "--again", "--once")
    print("combined", time.monotonic() - start, "seconds")
    check_stopped()
    assert outputs(combined) == expected

    # Even outside CI, a failing suite must return its normal report and leave no server.
    env.pop("CI")
    source = root / "greeting/src/main/kotlin/tandoor/example/greeting/Greeting.kt"
    source.write_text(source.read_text().replace("Pressed once", "Pressed one"))
    failed = invoke("build-test", ":app", "--again", success=False)
    assert [case["name"] for case in failed["failures"]] == ["once"], failed
    check_stopped()
    shutil.rmtree(root / ".tandoor")
    source.write_text("invalid Kotlin")
    assert invoke("build-test", ":app", success=False)["errors"]
    assert not list(out.rglob("TEST-*.xml"))
    check_stopped()

    lock = b"invalid\n"
    (root / "tandoor.lock").write_bytes(lock)
    rejected = invoke("build-test", ":app", success=False)
    assert "tandoor.lock" in str(rejected["errors"]) and not list(root.glob("worker-*.log"))
