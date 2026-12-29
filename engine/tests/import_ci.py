"""Shared checks for real Gradle project imports in CI."""
import json
import subprocess
import time


def refused(root, *command, advice=None):
    process = subprocess.run(["tandoor", *command, "--json"], cwd=root, text=True, stdout=subprocess.PIPE)
    data = json.loads(process.stdout)
    if process.returncode != 1 or data["ok"]:
        raise AssertionError(f"Expected {command[0]} to refuse, got exit {process.returncode}")
    if advice is not None:
        advice.extend(data.get("advice", []))
    return [e["message"] for e in data["errors"]]


def retry_import(root, variant, messages, delay, flags=()):
    """Return the next safe import command, or None to surface the failure.

    Both retries keep `flags`, so a resumed import accepts exactly what the
    first one did."""
    if delay is None or not messages:
        return None
    if (messages[0].startswith("Gradle failed,")
            and any("Received status code 429" in m for m in messages)
            and not (root / "tandoor.xdl").exists()):
        phase = "Gradle"
        command = ("import", *flags, "--variant", variant)
    elif (all(m.endswith(": the server says 429 Too Many Requests") for m in messages)
          and (root / ".tandoor/gradle.json").is_file()
          and (root / ".tandoor/import-pending").is_file()
          and (root / "tandoor.xdl").is_file()
          and not (root / "tandoor.lock").exists()):
        # Gradle already succeeded. Resume Tandoor resolution with this
        # checkout's model and generated files, without running Gradle again.
        phase = "Tandoor"
        command = ("import", *flags, "--model", ".tandoor/gradle.json")
    else:
        return None
    print(f"{phase} dependency download rate limited. Retrying in {delay}s.", flush=True)
    time.sleep(delay)
    return command


def import_variant(root, variant, advice=None):
    command = ("import", "--variant", variant)
    for delay in (60, 120, None):
        messages = refused(root, *command, advice=advice)
        command = retry_import(root, variant, messages, delay)
        if command is None:
            return messages
