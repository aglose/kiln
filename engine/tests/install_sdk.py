"""Install the requested SDK packages on CI, retrying interrupted downloads."""
import os
from pathlib import Path
import subprocess
import sys
import time


def install(packages):
    manager = Path(os.environ["ANDROID_HOME"]) / "cmdline-tools/latest/bin/sdkmanager"
    # sdkmanager checks installed packages on each invocation. Leave successful
    # installations intact and let the SDK manager verify each new archive.
    for delay in (0, 5, 15):
        if delay:
            print(f"Retrying Android SDK installation in {delay} seconds", flush=True)
            time.sleep(delay)
        result = subprocess.run([manager, *packages])
        if result.returncode == 0:
            return
    result.check_returncode()


if __name__ == "__main__":
    if not sys.argv[1:]:
        sys.exit("Pass one or more SDK package names")
    install(sys.argv[1:])
