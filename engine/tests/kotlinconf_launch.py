#!/usr/bin/env python3
"""Compare both pinned KotlinConf debug APKs on a fresh, English Android 16 AVD."""
import argparse
from pathlib import Path
import re
import subprocess
import time
from uuid import uuid4
from xml.etree import ElementTree

from kotlinconf_android import verify


PACKAGE = "com.jetbrains.kotlinconf"
MAIN = PACKAGE + "/org.jetbrains.kotlinconf.android.MainActivity"
PRIVACY = "Privacy notice"
NOTIFICATIONS = "Notifications"
START = "Let’s get started!"


def controls(xml):
    """Read app labels and tap targets from the Compose accessibility tree."""
    labels, buttons = set(), {}

    def visit(node, button=None):
        if node.get("package") != PACKAGE or node.get("visible-to-user") == "false":
            return
        match = re.fullmatch(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]", node.get("bounds", ""))
        if not match:
            return
        x, y, right, bottom = map(int, match.groups())
        if x >= right or y >= bottom:
            return
        # Android may expose the button text on a child of a clickable Box.
        if node.get("clickable") == "true":
            button = (x, y, right, bottom)
        if node.get("enabled") != "true":
            button = None
        for attr in ("text", "content-desc"):
            text = node.get(attr, "").strip()
            if text:
                labels.add(text)
                if button and text in ("Reject", "Accept", START) and buttons.setdefault(text, button) != button:
                    raise RuntimeError(f"Ambiguous tap target for {text!r}")
        for child in node:
            visit(child, button)

    for root in ElementTree.fromstring(xml):
        visit(root)
    return labels, buttons


def await_screen(adb, title, *actions):
    deadline = time.monotonic() + 90
    resumed, labels, buttons = [], set(), {}
    while True:
        dump = adb("shell", "dumpsys", "activity", "activities")
        resumed = [line.strip() for line in dump.splitlines() if "topResumedActivity=" in line]
        if any(MAIN in line.split() for line in resumed):
            # Never accept a stale dump if UI Automator fails during a transition.
            path = f"/data/local/tmp/kotlinconf-{uuid4().hex}.xml"
            try:
                result = adb("shell", "uiautomator", "dump", path)
                if path in result:
                    labels, buttons = controls(adb("exec-out", "cat", path))
                    if title in labels and all(a in buttons for a in actions):
                        return buttons
            finally:
                adb("shell", "rm", "-f", path)
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Missing {title} or its buttons {actions}. "
                               f"Foreground {resumed}, labels {sorted(labels)}, buttons {sorted(buttons)}")
        time.sleep(1)


def exercise(adb, apk):
    # adb's -R refuses to replace an existing installation. Never uninstall
    # on a failed install, including a package that predates the test.
    if "Success" not in adb("install", "-R", str(apk)).splitlines():
        raise RuntimeError(f"Could not install {apk}")
    try:
        result = adb("shell", "cmd", "package", "compile", "-m", "verify", "-f", PACKAGE)
        if "Success" not in result.splitlines():
            raise RuntimeError(f"DEX verification failed for {apk}: {result}")
        output = adb("shell", "am", "start", "-W", "-a", "android.intent.action.MAIN",
                     "-c", "android.intent.category.LAUNCHER", "-n", MAIN)
        lines = output.splitlines()
        if f"Activity: {MAIN}" not in lines or not {"Status: ok", "Status: timeout"}.intersection(lines):
            raise RuntimeError(output)
        buttons = await_screen(adb, PRIVACY, "Reject", "Accept")
        left, top, right, bottom = buttons["Reject"]
        x, y = (left + right) // 2, (top + bottom) // 2
        left, top, right, bottom = buttons["Accept"]
        if left <= x < right and top <= y < bottom:
            raise RuntimeError("Indistinguishable privacy choices")
        adb("shell", "input", "tap", str(x), str(y))
        await_screen(adb, NOTIFICATIONS, START)
    finally:
        if "Success" not in adb("uninstall", PACKAGE).splitlines():
            raise RuntimeError(f"Could not remove {PACKAGE} after testing {apk}")


def compare(serial, gradle, tandoor):
    def adb(*args):
        return subprocess.check_output(["adb", "-s", serial, *args], text=True, timeout=180)

    if (not re.fullmatch(r"emulator-\d+", serial)
            or adb("emu", "avd", "name").splitlines()[:1] != ["tandoor"]
            or adb("shell", "getprop", "ro.build.version.sdk").strip() != "36"):
        raise ValueError("Use a disposable Android 16 emulator named tandoor")
    if gradle.samefile(tandoor):
        raise ValueError("Provide separate Gradle and Tandoor APKs")
    verify(gradle)
    verify(tandoor)
    for tool, apk in [("Gradle", gradle), ("Tandoor", tandoor)]:
        if f"package:{PACKAGE}" in adb("shell", "pm", "list", "packages", "-u", PACKAGE).splitlines():
            raise RuntimeError(f"Refusing to replace existing {PACKAGE}")
        print(f"Launching {tool} APK on {serial}", flush=True)
        exercise(adb, apk)
        print(f"{tool} rendered Privacy notice and reached Notifications after Reject", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gradle", type=Path)
    parser.add_argument("tandoor", type=Path)
    parser.add_argument("--device", required=True)
    args = parser.parse_args()
    compare(args.device, args.gradle, args.tandoor)
