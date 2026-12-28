#!/usr/bin/env python3
"""Measure verified, offline, warm KotlinConf Android debug builds in two disposable projects."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
from statistics import median
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from kmp import TANDOOR
from kotlinconf_android import APP, APK, add_application, compare
from kotlinconf_core import REVISION, run
from kotlinconf_shared import prepare
from kotlinconf_ui import sha

ASSET = "app/shared/src/commonMain/composeResources/files/aboutlibraries.json"
PAYLOAD = "assets/composeResources/org.jetbrains.kotlinconf.generated.resources/files/aboutlibraries.json"
SOURCE = "app/shared/src/commonMain/kotlin/org/jetbrains/kotlinconf/MapHandler.kt"
MESSAGE = b"No MapHandler provided"


def verify(apk, text, payload):
    with ZipFile(apk) as package:
        if package.read(PAYLOAD) != payload:
            raise ValueError(f"{apk} contains stale shared resources")
        if not any(text in package.read(n) for n in package.namelist() if re.fullmatch(r"classes[0-9]*\.dex", n)):
            raise ValueError(f"{apk} lacks the expected Kotlin string {text!r}")


def profile(source, work, rounds):
    gradle, tandoor = prepare(source, work)
    add_application(gradle, tandoor)
    binary = str(Path(TANDOOR).resolve())
    commands = {
        "gradle": ["./gradlew", APP + ":assembleDebug", "--configuration-cache", "--no-build-cache", "--offline"],
        "tandoor": [binary, "build", APP, "--variant", "debug", "--locked", "--offline"],
    }
    roots = {"gradle": gradle, "tandoor": tandoor}
    env = dict(os.environ, TANDOOR_CACHE="off")
    for name in ("CI", "TANDOOR_OUT", "TANDOOR_REMOTE_CACHE_URL"):
        env.pop(name, None)
    env["PATH"] = str(Path(env["JAVA_HOME"]) / "bin") + os.pathsep + env["PATH"]
    asset = (gradle / ASSET).read_bytes()
    original = (gradle / SOURCE).read_bytes()
    assert original.count(MESSAGE) == 1
    samples = []
    run(tandoor, [binary, "lock", APP, "--variant", "debug", "--offline"], env)
    try:
        for name, cmd in commands.items():
            print(f"Warming {name}", flush=True)
            run(roots[name], cmd, env)
        products = list((tandoor / ".tandoor/debug").rglob("*.apk"))
        if len(products) != 1:
            raise ValueError(f"Expected one debug APK, got {products}")
        apks = {"gradle": gradle / APK, "tandoor": products[0]}
        baseline = compare(apks["gradle"], apks["tandoor"])
        for index in range(rounds):
            # The leading tool alternates. Use a fresh marker on every edit.
            order = list(commands)[::1 if index % 2 == 0 else -1]
            for name in order:
                root = roots[name]
                for phase in ("unchanged", "shared_kotlin", "undo_kotlin", "shared_asset", "undo_asset"):
                    text = f"MapHandler missing {index:03d}".encode() if phase == "shared_kotlin" else MESSAGE
                    payload = asset + b"\n" * (index + 1) if phase == "shared_asset" else asset
                    if phase in ("shared_kotlin", "undo_kotlin"):
                        (root / SOURCE).write_bytes(original.replace(MESSAGE, text))
                    if phase in ("shared_asset", "undo_asset"):
                        (root / ASSET).write_bytes(payload)
                    load = os.getloadavg()[0]
                    seconds = run(root, commands[name], env)
                    verify(apks[name], text, payload)
                    checksum = sha(apks[name].read_bytes())
                    if name == "tandoor" and text == MESSAGE and payload == asset and checksum != baseline[name]["apk_sha256"]:
                        raise ValueError("Tandoor failed to restore the original signed APK")
                    print(f"{name} {index + 1} {phase} {seconds:.3f}s", flush=True)
                    samples.append(dict(tool=name, round=index + 1, phase=phase, load_1min=load,
                                        seconds=seconds, apk_sha256=checksum))
    finally:
        run(tandoor, [binary, "stop"], env)
    medians = {name: {phase: median(s["seconds"] for s in samples if s["phase"] == phase and s["tool"] == name)
                      for phase in sorted({s["phase"] for s in samples})} for name in commands}
    commands["tandoor"][0] = "tandoor"
    return dict(revision=REVISION, tandoor_sha256=sha(Path(binary).read_bytes()), platform=platform.platform(),
                cpu_count=os.cpu_count(), commands=commands, baseline=baseline, samples=samples, median_seconds=medians)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="pinned checkout with the Gradle Android build already prepared")
    parser.add_argument("--rounds", type=int, default=4)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("use at least one round")
    with TemporaryDirectory(prefix="kotlinconf-profile-") as tmp:
        result = profile(args.source.resolve(), Path(tmp).resolve(), args.rounds)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, indent=2) + "\n")
    print(result["median_seconds"])
