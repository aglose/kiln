"""Check the first launch of the pinned DuckDuckGo internal build on a disposable AVD."""
import argparse
from pathlib import Path
import subprocess
import time


PACKAGE = "com.duckduckgo.mobile.android.debug"
LAUNCHER = PACKAGE + "/com.duckduckgo.app.launch.Launcher"
ONBOARDING = PACKAGE + "/com.duckduckgo.app.onboarding.ui.OnboardingActivity"


def launch(serial, apk):
    def adb(*args):
        return subprocess.check_output(["adb", "-s", serial, *args], text=True, timeout=120)

    if not serial.startswith("emulator-") or adb("shell", "getprop", "ro.build.version.sdk").strip() != "36":
        raise ValueError("Use a disposable Android 16 emulator")
    # Refuse to replace an existing installation or reuse its settings.
    if "Success" not in adb("install", "-R", str(apk)).splitlines():
        raise RuntimeError("Failed to install DuckDuckGo")
    output = adb("shell", "am", "start", "-W", "-a", "android.intent.action.MAIN",
                 "-c", "android.intent.category.LAUNCHER", "-n", LAUNCHER)
    # Android can reach the activity but time out waiting for its first
    # draw on a cold emulator. Still require it to resume below.
    lines = output.splitlines()
    late = "Status: timeout" in lines and f"Activity: {ONBOARDING}" in lines
    if "Status: ok" not in lines and not late:
        raise RuntimeError(output)
    deadline = time.monotonic() + 90
    while True:
        activities = adb("shell", "dumpsys", "activity", "activities")
        resumed = [line.strip() for line in activities.splitlines() if "topResumedActivity=" in line]
        if any(ONBOARDING in line for line in resumed):
            print("DuckDuckGo reached OnboardingActivity on Android 16")
            return
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Onboarding did not resume. Last foreground activity {resumed}")
        time.sleep(2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--device", required=True)
    args = parser.parse_args()
    launch(args.device, args.apk)
