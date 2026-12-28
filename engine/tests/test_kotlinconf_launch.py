"""Test KotlinConf's clean-install and Compose navigation checks without a device."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import kotlinconf_launch as launch


def node(text="", children="", clickable=False, bounds="[0,0][300,400]"):
    return (f'<node package="{launch.PACKAGE}" text="{text}" enabled="true" '
            f'clickable="{str(clickable).lower()}" bounds="{bounds}">{children}</node>')


REJECT = node(children=node("Reject"), clickable=True, bounds="[10,100][90,150]")
ACCEPT = node("Accept", clickable=True, bounds="[100,100][270,150]")
PRIVACY = "<hierarchy>" + node(children=node("Privacy notice") + REJECT + ACCEPT) + "</hierarchy>"
NOTIFICATIONS = "<hierarchy>" + node("Notifications") + node(launch.START, clickable=True) + "</hierarchy>"


class Device:
    """A disposable AVD with two installs and a transiently missing UI tree."""
    def __init__(self):
        self.commands = []
        self.name, self.api, self.installed = "tandoor", "36", ""
        self.install = "Success"
        self.compile = "Success"
        self.activity = launch.MAIN
        self.screens = iter([PRIVACY, NOTIFICATIONS] * 2)
        self.dumps = 0

    def __call__(self, command, *, text, timeout):
        assert command[:3] == ["adb", "-s", "emulator-5588"]
        args = command[3:]
        self.commands.append(args)
        if args == ["emu", "avd", "name"]:
            return self.name + "\nOK\n"
        if args == ["shell", "getprop", "ro.build.version.sdk"]:
            return self.api
        if args == ["shell", "pm", "list", "packages", "-u", launch.PACKAGE]:
            return self.installed
        if args[:2] == ["install", "-R"]:
            return self.install
        if args == ["shell", "cmd", "package", "compile", "-m", "verify", "-f", launch.PACKAGE]:
            return self.compile
        if args[:4] == ["shell", "am", "start", "-W"] and args[-2:] == ["-n", launch.MAIN]:
            return f"Status: timeout\nActivity: {self.activity}\n"
        if args == ["shell", "dumpsys", "activity", "activities"]:
            return f"topResumedActivity=ActivityRecord{{u0 {launch.MAIN} t1}}"
        if args[:3] == ["shell", "uiautomator", "dump"]:
            self.dumps += 1
            if self.dumps == 1:
                return "ERROR: null root node returned by UiTestAutomationBridge."
            return f"UI hierchary dumped to: {args[-1]}"
        if args[:2] == ["exec-out", "cat"]:
            return next(self.screens)
        if args[:3] in (["shell", "rm", "-f"], ["shell", "input", "tap"]):
            return ""
        if args == ["uninstall", launch.PACKAGE]:
            return "Success"
        raise AssertionError(args)


class Launch(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.apks = [Path(tmp.name) / name for name in ("gradle.apk", "tandoor.apk")]
        for path in self.apks:
            path.touch()
        self.device = Device()

    def compare(self, serial="emulator-5588"):
        with patch.object(launch.subprocess, "check_output", self.device), \
                patch.object(launch, "verify") as verify, patch.object(launch.time, "sleep"):
            launch.compare(serial, *self.apks)
            self.assertEqual([call.args[0] for call in verify.call_args_list], self.apks)

    def test_fresh_installs_and_only_reject_tapped(self):
        self.compare()
        sequence = [c for c in self.device.commands if c[0] in ("install", "uninstall")
                    or c[:2] == ["shell", "input"]]
        self.assertEqual(sequence, [c for apk in self.apks for c in (
            ["install", "-R", str(apk)], ["shell", "input", "tap", "50", "125"],
            ["uninstall", launch.PACKAGE])])
        paths = [c[-1] for c in self.device.commands if c[:2] == ["shell", "uiautomator"]]
        self.assertEqual(len(set(paths)), 5)
        self.assertEqual(paths, [c[-1] for c in self.device.commands if c[:2] == ["shell", "rm"]])

    def test_device_guards_before_install(self):
        with self.assertRaises(ValueError):
            self.compare("physical")
        self.assertFalse(self.device.commands)
        for self.device.name, self.device.api in [("other", "36"), ("tandoor", "34")]:
            with self.assertRaises(ValueError):
                self.compare()
        self.assertFalse(any(c[0] == "install" for c in self.device.commands))

    def test_existing_install_is_untouched(self):
        self.device.installed = "package:" + launch.PACKAGE
        with self.assertRaisesRegex(RuntimeError, "Refusing"):
            self.compare()
        self.assertFalse(any(c[0] in ("install", "uninstall") for c in self.device.commands))

    def test_install_failure_does_not_uninstall(self):
        self.device.install = "Failure [INSTALL_FAILED_ALREADY_EXISTS]"
        with self.assertRaisesRegex(RuntimeError, "install"):
            self.compare()
        self.assertEqual(self.device.commands[-1][0], "install")

    def test_same_apk_cannot_stand_in_for_both_builds(self):
        self.apks[1] = self.apks[0]
        with self.assertRaisesRegex(ValueError, "separate"):
            self.compare()
        self.assertFalse(any(c[0] == "install" for c in self.device.commands))

    def test_compile_or_launch_failure_cleans_up(self):
        for self.device.compile, self.device.activity in [("Failure", launch.MAIN), ("Success", "wrong/.Other")]:
            with self.assertRaises(RuntimeError):
                self.compare()
            self.assertEqual(self.device.commands[-1], ["uninstall", launch.PACKAGE])

    def test_invalid_controls_never_tapped(self):
        for replacement in (REJECT.replace(launch.PACKAGE, "other.app"),
                            REJECT.replace('enabled="true"', 'enabled="false"'),
                            REJECT.replace('[90,150]', '[10,100]'),
                            REJECT.replace('enabled="true"', 'enabled="true" visible-to-user="false"')):
            labels, buttons = launch.controls(PRIVACY.replace(REJECT, replacement))
            self.assertIn(launch.PRIVACY, labels)
            self.assertNotIn("Reject", buttons)

    def test_resumed_activity_and_privacy_alone_do_not_pass(self):
        self.device.dumps = 1
        self.device.screens = iter([PRIVACY, PRIVACY])
        with patch.object(launch.time, "monotonic", side_effect=[0, 1, 92]):
            with self.assertRaisesRegex(RuntimeError, "Missing Notifications"):
                self.compare()
        self.assertEqual(self.device.commands[-1], ["uninstall", launch.PACKAGE])

    def test_reject_center_inside_accept_never_tapped(self):
        self.device.dumps = 1
        self.device.screens = iter([PRIVACY.replace("[100,100]", "[40,100]")])
        with self.assertRaisesRegex(RuntimeError, "Indistinguishable"):
            self.compare()
        self.assertFalse(any(c[:2] == ["shell", "input"] for c in self.device.commands))
        self.assertEqual(self.device.commands[-1], ["uninstall", launch.PACKAGE])
