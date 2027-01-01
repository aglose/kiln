"""The steps of the action `engine` that are neither engine/install_prebuilt.py nor actions/cache."""
import fcntl
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys

REPO = "https://github.com/aglose/tandoor"
COMMIT = re.compile("[0-9a-f]{40}")
SHA256 = re.compile("[0-9a-f]{64}")


def env(name):
    return os.environ.get(name, "").strip()


def started():
    """What `start` leaves for `finish`."""
    return Path(env("RUNNER_TEMP")) / "tandoor-engine/started.json"


def pending_digest(program):
    """Only the exact path returned by step: start can use its prebuilt pin for a cache lookup."""
    if not started().is_file():
        return None
    pin = json.loads(started().read_text())
    if pin["from"] != "prebuilt" or program != pin["path"]:
        return None
    if (not COMMIT.fullmatch(pin["commit"]) or not SHA256.fullmatch(pin["sha256"])
            or Path(program) != started().parent / pin["commit"] / "tandoor"):
        sys.exit("invalid pending engine pin")
    return pin["sha256"]


def output(values):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        print(*(f"{name}={value}" for name, value in values.items()), sep="\n", file=out)


def pin():
    """Which binary, and where it comes from. Only an exact pin is accepted: a branch or a tag can move."""
    if env("STEP") not in ("", "start", "finish"):
        sys.exit("step is start, finish or nothing")
    if env("STEP") == "finish":
        if env("COMMIT") or env("SHA256") or env("PIN_FILE"):
            sys.exit("step: finish takes the engine that step: start began to fetch, so give the pin only there")
        if not started().is_file():
            sys.exit("step: finish needs an earlier step: start in the same job")
        output(json.loads(started().read_text()))
        return started().unlink()
    commit, sha256, file = env("COMMIT"), env("SHA256"), env("PIN_FILE")
    if file:
        if commit or sha256:
            sys.exit("give either pin-file, or commit and sha256")
        commit, _, sha256 = (Path(env("GITHUB_WORKSPACE")) / file).read_text(encoding="utf-8").strip().partition(":")
    if not COMMIT.fullmatch(commit) or sha256 and not SHA256.fullmatch(sha256):
        sys.exit("the pin is a full commit in lower case and the SHA-256 of its binary")
    if env("SOURCE") not in ("true", "false"):
        sys.exit("source is true or false")
    machine = platform.system(), platform.machine()
    published = sha256 and machine == ("Linux", "x86_64")
    if not published and env("SOURCE") != "true":
        sys.exit("there is no published binary for this machine" if sha256 else "sha256 is missing. Without it there is nothing to "
                 "compare the binary with, and compiling needs source: true")
    # The runner image is part of the key, because the program uses its C library.
    image = "-".join((env("ImageOS") or machine[0], machine[1]))
    program = Path(env("RUNNER_TEMP")) / "tandoor-engine" / commit / "tandoor"
    values = {"commit": commit, "sha256": sha256, "path": str(program), "from": "prebuilt" if published else "source",
              "cache-key": f"tandoor-engine-v1-{image}-{commit}", "arriving": env("ARRIVING")}
    output(values)
    if env("STEP") == "start":
        started().parent.mkdir(parents=True, exist_ok=True)
        started().write_text(json.dumps(values))


def fetch():
    """install_prebuilt.py in a process of its own. As in engine/sdk_packages.py, it holds a lock until it has ended."""
    program = Path(env("PROGRAM"))
    program.parent.mkdir(parents=True, exist_ok=True)
    # Nothing that an earlier step left there can pass for the program that this one checks.
    program.unlink(missing_ok=True)
    state = os.open(program.with_name("state"), os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
    fcntl.flock(state, fcntl.LOCK_EX)
    with open(program.with_name("log"), "wb") as log:
        subprocess.Popen([sys.executable, "-I", "-B", __file__, "fetching", str(state)], pass_fds=[state], stdin=subprocess.DEVNULL, stdout=log,
                         stderr=log, start_new_session=True)


def fetching():
    installer = Path(__file__).resolve().parents[2] / "engine/install_prebuilt.py"
    r = subprocess.run([sys.executable, "-I", "-B", str(installer), env("COMMIT"), "--sha256", env("SHA256"), "--to", env("PROGRAM")])
    os.write(int(sys.argv[2]), b"installed" if r.returncode == 0 else b"failed")


def installed(program):
    """Wait for the installer, including GitHub's attestation check. Leave its result for step: finish."""
    with open(program.with_name("state"), encoding="utf-8") as state:
        fcntl.flock(state, fcntl.LOCK_SH)
        return state.read() == "installed"


def fetched():
    program = Path(env("PROGRAM"))
    ok = installed(program)
    print(program.with_name("log").read_text(errors="replace"), end="", flush=True)
    if not ok:
        sys.exit("the engine could not be installed")


def compile_():
    program, saved = Path(env("PROGRAM")), Path("~/.cache/tandoor-engine/tandoor").expanduser()
    if env("SAVED") != "true" or not saved.is_file():
        source = Path(env("RUNNER_TEMP")) / "tandoor-source"
        shutil.rmtree(source, ignore_errors=True)

        def git(*args):
            return subprocess.run(["git", "-C", str(source), *args], check=True, stdout=subprocess.PIPE, text=True).stdout.strip()

        source.mkdir()
        git("init", "--quiet")
        git("fetch", "--quiet", "--depth=1", REPO, env("COMMIT"))
        git("checkout", "--quiet", "--detach", "FETCH_HEAD")
        if git("rev-parse", "HEAD") != env("COMMIT"):
            sys.exit("the checkout is not the pinned commit")
        # No token: build scripts of the dependencies run here.
        clean = {k: v for k, v in os.environ.items() if k not in ("GH_TOKEN", "GITHUB_TOKEN")}
        subprocess.run(["cargo", "build", "--locked", "--release", "--manifest-path", str(source / "engine/Cargo.toml"),
                        "--target-dir", str(source / "target"), "-p", "tandoor"], check=True, env=clean)
        saved.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(source / "target/release/tandoor", saved)
        shutil.rmtree(source)
    program.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy(saved, program)
    program.chmod(0o755)


def ready():
    program = env("PROGRAM")
    r = subprocess.run([program, "help"], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    # It prints its commands and then says that this one is unknown, so its status is no answer.
    if "tandoor build" not in r.stdout:
        sys.exit("the program does not start here. The published one is made for Ubuntu 24.04:\n" + r.stdout[-500:])
    with open(os.environ["GITHUB_PATH"], "a", encoding="utf-8") as out:
        print(Path(program).parent, file=out)


def packages():
    """Waits for the SDK packages. A program that does not know of late ones would build without them, so it gets them all now."""
    if env("NDK_LATER") not in ("true", "false"):
        sys.exit("ndk-later is true or false")
    later = env("NDK_LATER") == "true"
    if later and b"TANDOOR_SDK_ARRIVING" not in Path(env("PROGRAM")).read_bytes():
        print("This engine cannot wait for the NDK, so this step does")
        later = False
    subprocess.run([sys.executable, "-I", "-B", str(Path(__file__).resolve().parents[2] / "engine/sdk_packages.py"), "--finish",
                    *(["--later", "ndk;"] if later else [])], check=True)
    if later:
        with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as out:
            print(f"TANDOOR_SDK_ARRIVING={env('TANDOOR_SDK_ARRIVING')}", file=out)


if __name__ == "__main__":
    {"pin": pin, "fetch": fetch, "fetching": fetching, "fetched": fetched, "compile": compile_, "ready": ready, "packages": packages}[sys.argv[1]]()
