"""A compiler JVM warmed on one app, saved with CRaC, and brought back for clean builds of another one.

TRAIN is the app to train on, APP and CASE say what is timed. Both are recorded on this runner; images and sources never leave it.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent), str(HERE.parents[2])]
import clean_race as race
import pairs
from tandoorlib import warm

WORK, TIMED, OTHER = Path("/home/runner/warm"), Path("/home/runner/race"), Path("/home/runner/train")
TEMURIN = Path(os.environ["JAVA_HOME"])
ZULU = "https://cdn.azul.com/zulu/bin/zulu21.54.203-ca-crac-jdk21.0.13.1.1-linux_x64.tar.gz"
WRAPPER = r"""#!/bin/bash
for a in "$@"; do case "$a" in tandoor.Worker) worker=1;; -XX:FreqInlineSize=100) r8=1;; esac; done
if [ -n "$worker" ] && [ -n "$RECORD" ]; then
  name="$RECORD/$(date +%%s%%N)-$$"
  printf '%%s\0' "$@" > "$name.args"
  tee "$name.requests" | "%(java)s" "$@"
  exit
fi
if [ -n "$worker" ] && [ -z "$r8" ] && [ -n "$WARM_IMAGE" ]; then
  d=$(mktemp -d /dev/shm/warm-XXXXXX)
  zstd -q -d -T0 "$WARM_IMAGE/core.img.zst" -o "$d/core.img" && cp "$WARM_IMAGE/engine" "$d/" || exit 9
  (sleep 5; rm -rf "$d") < /dev/null > /dev/null 2>&1 &
  exec "%(zulu)s/bin/java" "-XX:CRaCRestoreFrom=$d"
fi
exec "%(java)s" "$@"
"""


def point(root, app, case):
    race.RACE = root
    race.HOME, race.STORE, race.NOTHING, race.APP, race.OUT = (root / n for n in ("home", "store", "nothing", "app", "out"))
    os.environ.update(APP=app, CASE=case)


def fake_jdk(zulu):
    jdk = WORK / "jdk"
    (jdk / "bin").mkdir(parents=True)
    for f in [*TEMURIN.iterdir(), *(TEMURIN / "bin").iterdir()]:
        if f.name not in ("bin", "java"):
            (jdk / f.relative_to(TEMURIN)).symlink_to(f)
    java = jdk / "bin/java"
    java.write_text(WRAPPER % dict(java=TEMURIN / "bin/java", zulu=zulu))
    java.chmod(0o755)
    return jdk


def record(root, app, case, source):
    """One clean build with downloads. -> the options of its compiler JVM and all requests"""
    point(root, app, case)
    os.chdir(source)
    race.prepare()
    folder = root / "recorded"
    folder.mkdir()
    race.fresh("tandoor")
    pairs.EXTRA["RECORD"] = str(folder)
    race.build("tandoor", False)
    del pairs.EXTRA["RECORD"]
    race.stop_all()
    file = max(folder.glob("*.requests"), key=lambda f: f.stat().st_size)
    messages = [[line.split("\t", 1) for line in m.split("\n") if line] for m in file.read_text().split("\n\n") if m.strip()]
    return file.with_suffix(".args").read_bytes().decode().split("\0")[:-1], messages


def value(m, name):
    return next((v for k, v in m if k == name), None)


def step(messages, name):
    return [m for m in messages if value(m, "step") == name]


def train(zulu, args, ours, theirs):
    """`ours` is the work of the app to train on, `theirs` only gives the versions and places of the tools."""
    compiler = max(([x for x in m if x[0] == "compiler"] for m in step(theirs, "kotlin")), key=len)
    d8 = [x for x in (step(theirs, "dex") or [[]])[0] if x[0] == "d8"]
    plugins = {Path(v).name for m in step(theirs, "kotlin") for k, v in m if k in ("plugin", "child-plugin")}
    work = []
    for m in step(ours, "kotlin"):
        work.append(compiler + [["child-plugin" if k == "plugin" else k, v] for k, v in m if k not in ("compiler", "base")])
    print("Kotlin steps to train with:", len(work), "their plugins:", sorted({Path(v).name for m in work for k, v in m if k == "child-plugin"}), "timed app's:", sorted(plugins), flush=True)
    dexes = [d8 + [x for x in m if x[0] != "d8"] for m in step(ours, "dex")] if d8 else []
    options = [a for a in args if not a.startswith(("-XX:TieredStopAtLevel", "-XX:FreqInlineSize"))]
    clean = dict(PATH="/usr/bin:/bin", HOME=str(WORK / "home"), LANG="C.UTF-8")
    image, folder = WORK / "image", WORK / "packed"
    folder.mkdir()
    at = options.index("-cp")
    command = [zulu / "bin/java", *options[:at], "-XX:FreqInlineSize=40", f"-XX:CPUFeatures={warm._cpu(zulu, clean)}", "-XX:UseAVX=2",
               f"-Djdk.crac.resource-policies={HERE.parents[2] / 'warm/policies.yaml'}", f"-XX:CRaCCheckpointTo={image}", *options[at:]]
    (WORK / "home").mkdir()
    log = open(WORK / "train.log", "w+b")
    p = subprocess.Popen(list(map(str, command)), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, cwd=TIMED, env=dict(clean, GLIBC_TUNABLES=warm.GLIBC))

    def send(m):
        p.stdin.write(("".join(f"{k}\t{v}\n" for k, v in m) + "\n").encode())
        p.stdin.flush()

    start = time.monotonic()
    for i in range(int(os.environ.get("TRAINING", "12"))):
        t = time.monotonic()
        for m in work + (dexes if i < 5 else []):
            for n in ("out", "ic", "names", "state"):
                if (v := value(m, n)) and Path(v).exists():
                    shutil.rmtree(v) if Path(v).is_dir() else Path(v).unlink()
            send(m)
            answer = []
            while (line := p.stdout.readline().decode()) not in ("\n", ""):
                answer.append(line)
            if "ok\ttrue\n" not in answer:
                log.seek(0)
                public = os.environ["TRAIN"] == race.KOTLINCONF
                sys.exit(f"a training step failed: {value(m, 'step')} " + (("".join(answer)[-3000:] + log.read()[-2000:].decode(errors="replace")) if public else ""))
        print("training round", i + 1, round(time.monotonic() - t, 1), "s", flush=True)
    t = time.monotonic()
    send([["step", "checkpoint"]])
    p.wait(timeout=180)
    log.seek(0)
    if not (image / "core.img").exists():
        text = [line[:300] for line in log.read().decode(errors="replace").splitlines() if "xception" in line or "rror" in line or "path" in line.lower()]
        sys.exit("not saved:\n" + "\n".join(text[:20]))
    why = warm._portable(image / "core.img")
    subprocess.run(["zstd", "-q", "-10", "-T0", image / "core.img", "-o", folder / "core.img.zst"], check=True)
    shutil.copy(image / "engine", folder)
    print("image", dict(training=round(t - start, 1), saving=round(time.monotonic() - t, 1), mb=round((image / "core.img").stat().st_size / 1e6), packed_mb=round((folder / "core.img.zst").stat().st_size / 1e6, 1), not_portable=why), flush=True)
    shutil.rmtree(image)
    return folder


def main():
    here = Path.cwd()
    app, case, other = os.environ["APP"], os.environ["CASE"], os.environ["TRAIN"]
    zulu = WORK / "zulu"
    zulu.mkdir(parents=True)
    subprocess.run(f"curl -fsSL --retry 3 '{ZULU}' | tar -xz --strip-components=1 -C '{zulu}'", shell=True, check=True)
    os.environ["JAVA_HOME"] = str(fake_jdk(zulu))
    _, ours = record(OTHER, other, "debug", here / other)
    args, theirs = record(TIMED, app, case, here / app)
    # The compilers' conversation of the timed build. In an optimized one R8 has a JVM of its own.
    os.environ["WARM_IMAGE"] = str(train(zulu, args, ours, theirs))
    os.chdir(here)
    pairs.main(lambda: None)


if __name__ == "__main__":
    try:
        main()
    except race.Failed as error:
        sys.exit(f"failed: {error}")
