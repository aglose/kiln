"""Compare a disposable checkout of the pinned DuckDuckGo revision with Gradle."""
import argparse
import json
from pathlib import Path
import subprocess
import time


def refused(root, *command):
    process = subprocess.run(["kiln", *command, "--json"], cwd=root, text=True, stdout=subprocess.PIPE)
    data = json.loads(process.stdout)
    if process.returncode != 1 or data["ok"]:
        raise AssertionError(f"Expected {command[0]} to refuse, got exit {process.returncode}")
    return [e["message"] for e in data["errors"]]


def import_play_debug(root):
    # A throttled Gradle download fails before Kiln writes the import.
    # Reuse completed downloads, but never retry a comparison failure.
    for delay in (60, 120, None):
        messages = refused(root, "import", "--variant", "playDebug")
        if (delay is None or not messages or not messages[0].startswith("Gradle failed,")
                or not any("Received status code 429" in m for m in messages)):
            return messages
        print(f"Gradle dependency download rate limited. Retrying in {delay}s.", flush=True)
        time.sleep(delay)


def check(root):
    if (root / "kiln.xdl").exists() or (root / ".kiln").exists():
        raise ValueError("Use a fresh disposable checkout")
    messages = import_play_debug(root)
    # This is a comparison test. Resolver failures and new gaps must fail CI.
    expected = {
        "- :privacy-config-internal: Kiln cannot verify Gradle's added actions on :privacy-config-internal:copyConfigPatches",
        "- :privacy-config-internal: Kiln cannot verify Gradle's task :privacy-config-internal:copyConfigPatches wired to :privacy-config-internal:preBuild",
        "- :privacy-config-internal: Gradle adds a source or generated directory that Kiln does not supply: privacy-config/privacy-config-internal/build/generated/assets/configPatches",
        "- Kiln follows version 9.3.2 of the Android plugin, and the project uses 9.5.3",
        "- the plugin FulladlePlugin (:): Kiln does not know what it does",
        "- the plugin RefreshVersionsCorePlugin (:): Kiln does not know what it does",
    }
    if len(messages) != len(expected) + 2 or set(messages[1:-1]) != expected:
        raise AssertionError("Unexpected import result\n" + "\n".join(messages[:12])[:2400])
    model = json.loads((root / ".kiln/gradle.json").read_text())
    assert model["variant"] == "playDebug" and len(model["modules"]) == 206
    app = next(m for m in model["modules"] if m["path"] == ":app")
    ranked = sorted(app["runtime"], key=lambda entry: entry["rank"])
    gradle = [entry.get("module") or entry["lib"] for entry in ranked]
    section = (root / "kiln.lock").read_text().split("[runtime :app playDebug]\n")[1].split("\n[")[0]
    kiln = [line.split("#")[0] for line in section.strip().splitlines()]
    assert len(gradle) == 410 and kiln == gradle, "DuckDuckGo runtime graph changed"
    assert len(app["deviceCompile"]) == 372 and len(app["deviceRuntime"]) == 131
    assert "last import did not pass" in refused(root, "build", "--offline", "--locked")[0]
    print("206 modules, 410 ordered runtime entries, six known diagnostics, build blocked")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    check(parser.parse_args().project.resolve())
