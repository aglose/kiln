"""Run the project's Gradle checks and require specific tasks in plain output."""
import re
import subprocess
import sys


def main(args):
    split = args.index("--") if "--" in args else len(args)
    required = set(args[:split])
    selectors = args[split + 1:] if split < len(args) else args
    if not required or not selectors or any(not re.fullmatch(r"(:[^:\s]+)+", t) for t in required):
        sys.exit("usage: python3 static_checks.py :module:checkTask [...] [-- GRADLE_TASKS_AND_OPTIONS...]")

    outcomes = {task: set() for task in required}
    command = ["./gradlew", "--console=plain", "--continue", *selectors]
    try:
        with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, errors="replace") as run:
            for line in run.stdout:
                print(line, end="", flush=True)
                match = re.fullmatch(r"> Task (:\S+)(?: (.*))?", line.rstrip())
                if match and match[1] in required:
                    outcomes[match[1]].add(match[2] or "executed")
    except OSError as error:
        sys.exit(f"Cannot run ./gradlew from the project root: {error}")

    failed = False
    for task in sorted(required):
        states = outcomes[task] or {"missing from plain Gradle output"}
        for state in sorted(states - {"executed", "UP-TO-DATE", "FROM-CACHE"}):
            print(f"Required check {task} was {state}", file=sys.stderr)
            failed = True
    return run.returncode or int(failed)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
