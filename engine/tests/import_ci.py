"""Shared checks for real Gradle project imports in CI."""
import json
import re
import subprocess
import time


def resolver_rate_limit(message):
    # Problem::all keeps solve.rs's indented consumer list in the diagnostic.
    # A separate "and N more" truncates errors of unknown kind, so never
    # discard that diagnostic or any other non-429 line.
    reason, newline, detail = message.partition("\n")
    if "\r" in reason or not re.search(r"(?:^|: )https?://\S+: the server says 429 Too Many Requests\Z", reason):
        return False
    if not newline:
        return True
    context = re.fullmatch(r"  used by ([^\r\n]+?)(?: and ([1-9][0-9]*) more)?", detail)
    if not context:
        return False
    owners = context[1].split(", ")
    # Up to four project paths or external module coordinates.
    return (len(owners) <= 4 and (not context[2] or len(owners) == 4)
            and all(re.fullmatch(r"(?::[\w.@-]+)+|[\w.-]+:[\w.-]+(?::[\w.+-]+)?", owner)
                    for owner in owners))


def resolver_rate_limits(messages):
    # solve.rs classifies a truncated tail only after checking every hidden error.
    if len(messages) == 21 and re.fullmatch(r"and [1-9][0-9]* more: the server says 429 Too Many Requests", messages[-1]):
        messages = messages[:20]
    return all(resolver_rate_limit(m) for m in messages)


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
    elif (resolver_rate_limits(messages)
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
        if command not in (("import",), ("import", "--accept-gaps")) or result.returncode != 1 or data["ok"] or data.get("gaps"):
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
