"""Shared checks for real Gradle project imports in CI."""
import json
import subprocess
import time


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


def tandoor(root, variant, *command, env=None):
    args = (*command, "--variant", variant)
    for delay in (60, 120, None):
        result = subprocess.run(["tandoor", *args, "--json"],
                                cwd=root, text=True, stdout=subprocess.PIPE, env=env)
        data = json.loads(result.stdout)
        if command not in (("import",), ("import", "--accept-gaps")) or result.returncode != 1 or data["ok"]:
            break
        errors = [error["message"] for error in data.get("errors", [])]
        args = retry_import(root, variant, errors, delay, command[1:])
        if args is None:
            break
    if result.returncode or not data["ok"]:
        # Repeated per-module diagnostics can hide lint's final error.
        detail = result.stdout
        if len(detail) > 6000:
            detail = detail[:3000] + "\n...\n" + detail[-3000:]
        raise RuntimeError(f"{command[0]} failed\n{detail}")
    return data
