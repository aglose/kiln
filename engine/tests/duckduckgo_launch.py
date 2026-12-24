"""Require onboarding and a rendered new tab in the pinned DuckDuckGo internal build."""
import argparse
from pathlib import Path
import re
import subprocess
import time


PACKAGE = "com.duckduckgo.mobile.android.debug"
LAUNCHER = PACKAGE + "/com.duckduckgo.app.launch.Launcher"
ONBOARDING = PACKAGE + "/com.duckduckgo.app.onboarding.ui.OnboardingActivity"
BROWSER = PACKAGE + "/com.duckduckgo.app.browser.BrowserActivity"
NEW_TAB = "newTabRootLayout"


def new_tab_visible(adb):
    # DuckDuckGo's benchmark waits for this layout. The keyboard can take
    # accessibility focus, so inspect the app's view hierarchy directly.
    browser = False
    for line in adb("shell", "dumpsys", "activity", "top").splitlines():
        if line.strip().startswith("ACTIVITY "):
            browser = line.strip().startswith(f"ACTIVITY {BROWSER} ")
        if browser and f":id/{NEW_TAB}" in line:
            # A visible view has a V flag and nonempty bounds (left,top-right,bottom).
            bounds = re.search(r"\sV\S*\s+\S+\s+(-?\d+),(-?\d+)-(-?\d+),(-?\d+)\s", line)
            if bounds:
                left, top, right, bottom = map(int, bounds.groups())
                if left < right and top < bottom:
                    return True
    return False


def await_screen(adb, activity):
    deadline = time.monotonic() + 90
    while True:
        activities = adb("shell", "dumpsys", "activity", "activities")
        resumed = [line.strip() for line in activities.splitlines() if "topResumedActivity=" in line]
        if any(activity in line for line in resumed) and (activity != BROWSER or new_tab_visible(adb)):
            return
        if time.monotonic() >= deadline:
            target = NEW_TAB if activity == BROWSER else activity
            raise RuntimeError(f"Did not see {target}. Last foreground activity {resumed}")
        time.sleep(2)


def launch(serial, apk):
    def adb(*args):
        return subprocess.check_output(["adb", "-s", serial, *args], text=True, timeout=120)

    if not serial.startswith("emulator-") or adb("shell", "getprop", "ro.build.version.sdk").strip() != "36":
        raise ValueError("Use a disposable Android 16 emulator")
    # Refuse to replace an existing installation or reuse its settings.
    if "Success" not in adb("install", "-R", str(apk)).splitlines():
        raise RuntimeError("Failed to install DuckDuckGo")
    # Keep DEX verification outside the app startup watchdog. The debug APK
    # has hundreds of DEX files and the emulator can still be finishing boot.
    compiled = adb("shell", "cmd", "package", "compile", "-m", "verify", "-f", PACKAGE)
    if "Success" not in compiled.splitlines():
        raise RuntimeError(compiled)

    def start(activity, *extras):
        output = adb("shell", "am", "start", "-W", "-a", "android.intent.action.MAIN",
                     "-c", "android.intent.category.LAUNCHER", "-n", LAUNCHER, *extras)
        lines = output.splitlines()
        # am's own draw timeout can expire after it routes to the correct
        # activity. Require independent evidence that the screen resumed.
        if "Status: ok" not in lines and not ("Status: timeout" in lines and f"Activity: {activity}" in lines):
            raise RuntimeError(output)
        await_screen(adb, activity)

    start(ONBOARDING)
    print("DuckDuckGo reached OnboardingActivity on Android 16", flush=True)
    # BenchmarkSupport.kt uses these string extras in the internal build.
    # LaunchBridgeActivity reads them only on creation. A warm start can
    # resume the old task, and the UI skip button needs a live config download.
    adb("shell", "am", "force-stop", PACKAGE)
    start(BROWSER, "--es", "isMacrobenchmark", "true", "--es", "skipOnboarding", "true")
    print("DuckDuckGo rendered the browser's new tab after a seeded restart")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("--device", required=True)
    args = parser.parse_args()
    launch(args.device, args.apk)
