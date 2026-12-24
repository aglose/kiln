"""Shared assertions for real Gradle projects whose imports still have gaps."""
import json
import subprocess
import time


def refused(root, *command, advice=None):
    process = subprocess.run(["kiln", *command, "--json"], cwd=root, text=True, stdout=subprocess.PIPE)
    data = json.loads(process.stdout)
    if process.returncode != 1 or data["ok"]:
        raise AssertionError(f"Expected {command[0]} to refuse, got exit {process.returncode}")
    if advice is not None:
        advice.extend(data.get("advice", []))
    return [e["message"] for e in data["errors"]]


def import_variant(root, variant, advice=None):
    # A throttled Gradle download fails before Kiln writes the import.
    # Reuse completed downloads, but never retry a comparison failure.
    for delay in (60, 120, None):
        messages = refused(root, "import", "--variant", variant, advice=advice)
        if (delay is None or not messages or not messages[0].startswith("Gradle failed,")
                or not any("Received status code 429" in m for m in messages)
                or (root / "kiln.xdl").exists()):
            return messages
        print(f"Gradle dependency download rate limited. Retrying in {delay}s.", flush=True)
        time.sleep(delay)
