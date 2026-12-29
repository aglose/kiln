"""Exercise the pinned launch sequence without touching a device."""
import unittest
from unittest.mock import patch

import duckduckgo_launch as fixture


BRIDGE_TIMEOUT = ("Status: timeout\nLaunchState: UNKNOWN (-1)\n"
                  f"Activity: {fixture.BRIDGE}\nWaitTime: 15528\nComplete\n")


def resumed(activity):
    return "topResumedActivity=ActivityRecord{9ac71f u0 " + activity + " t1}"


class Launch(unittest.TestCase):
    def test_ordinary_first_launch_then_seeded_browser(self):
        commands = []
        screens = iter([fixture.ONBOARDING, fixture.BROWSER, fixture.BROWSER])
        launches = iter([fixture.ONBOARDING, fixture.BROWSER])
        views = iter(["", f"ACTIVITY {fixture.BROWSER} pid=123\n"
                       "  android.widget.LinearLayout{ade V.E...... ........ 0,0-320,280 #7f0b0885 app:id/newTabRootLayout}"])

        def adb(command, **kwargs):
            self.assertEqual(command[:3], ["adb", "-s", "emulator-5554"])
            args = command[3:]
            commands.append(args)
            if args[:2] == ["shell", "getprop"]:
                return "36\n"
            if args == ["install", "-R", "internal.apk"]:
                return "Success\n"
            if args == ["shell", "cmd", "package", "compile", "-m", "verify", "-f", fixture.PACKAGE]:
                return "Success\n"
            if args[:3] == ["shell", "am", "start"]:
                return f"Status: timeout\nActivity: {next(launches)}\nWaitTime: 29690\nComplete\n"
            if args == ["shell", "am", "force-stop", fixture.PACKAGE]:
                return ""
            if args == ["shell", "dumpsys", "activity", "activities"]:
                return "topResumedActivity=ActivityRecord{u0 " + next(screens) + " t1}"
            if args == ["shell", "dumpsys", "activity", "top"]:
                return next(views)
            self.fail(args)

        with patch.object(fixture.subprocess, "check_output", adb), patch.object(fixture.time, "sleep"):
            fixture.launch("emulator-5554", "internal.apk")
        actions = [c for c in commands if c[:2] == ["shell", "am"]]
        self.assertEqual(len(actions), 3)
        self.assertEqual(actions[0][-2:], ["-n", fixture.LAUNCHER])
        self.assertEqual(actions[1], ["shell", "am", "force-stop", fixture.PACKAGE])
        self.assertEqual(actions[2], actions[0] + ["--es", "isMacrobenchmark", "true", "--es", "skipOnboarding", "true"])
        self.assertEqual(commands.count(["shell", "dumpsys", "activity", "top"]), 2)

    def test_bridge_timeouts_must_progress_to_each_screen_without_relaunch(self):
        view = (f"ACTIVITY {fixture.BROWSER} pid=123\n"
                "View{ade V.E...... ........ 0,0-320,280 #7f0b0885 app:id/newTabRootLayout}")
        responses = ["36", "Success", "Success",
                     BRIDGE_TIMEOUT, resumed(fixture.BRIDGE), resumed(fixture.ONBOARDING), "",
                     BRIDGE_TIMEOUT, resumed(fixture.BRIDGE), resumed(fixture.BROWSER), view]
        with (patch.object(fixture.subprocess, "check_output", side_effect=responses) as adb,
              patch.object(fixture.time, "sleep") as sleep):
            fixture.launch("emulator-5554", "internal.apk")
        self.assertEqual(sum(c.args[0][3:6] == ["shell", "am", "start"] for c in adb.call_args_list), 2)
        self.assertEqual(sleep.call_count, 2)
        self.assertEqual(adb.call_args.args[0][3:], ["shell", "dumpsys", "activity", "top"])

    def test_stuck_bridge_or_wrong_foreground_never_passes(self):
        for line in (resumed(fixture.BRIDGE), resumed(fixture.ONBOARDING + "Extra"),
                     resumed("other." + fixture.ONBOARDING), "topResumedActivity=" + fixture.ONBOARDING + "Extra",
                     "not" + resumed(fixture.ONBOARDING)):
            responses = ["36", "Success", "Success", BRIDGE_TIMEOUT, line]
            with (self.subTest(screen=line), patch.object(fixture.subprocess, "check_output", side_effect=responses),
                  patch.object(fixture.time, "monotonic", side_effect=[0, 90]), self.assertRaisesRegex(
                      RuntimeError, "Did not see .*OnboardingActivity")):
                fixture.launch("emulator-5554", "internal.apk")

    def test_wrong_ambiguous_and_error_responses_fail_before_polling(self):
        for response in (BRIDGE_TIMEOUT.replace(fixture.PACKAGE, "other.app"),
                         BRIDGE_TIMEOUT.replace(fixture.BRIDGE, fixture.BRIDGE + "Extra"),
                         BRIDGE_TIMEOUT.replace("timeout", "error"), "Status: timeout",
                         "Status: ok\n" + BRIDGE_TIMEOUT, BRIDGE_TIMEOUT + "Status: timeout",
                         BRIDGE_TIMEOUT + f"Activity: {fixture.ONBOARDING}",
                         BRIDGE_TIMEOUT + "Error: Activity not started",
                         "Status: ok\nError type 3", "Status: ok\nActivity: wrong.app/.Activity"):
            with (self.subTest(response=response), patch.object(fixture.subprocess, "check_output",
                  side_effect=["36", "Success", "Success", response]), self.assertRaisesRegex(RuntimeError, "Status:")):
                fixture.launch("emulator-5554", "internal.apk")

    def test_bridge_to_browser_still_requires_the_exact_visible_new_tab(self):
        views = (f"ACTIVITY {fixture.BROWSER} pid=123\n"
                 "View{ade V.E...... ........ 0,0-320,280 #7f0b0885 app:id/newTabRootLayoutOther}")
        responses = ["36", "Success", "Success", "Status: ok", resumed(fixture.ONBOARDING), "",
                     BRIDGE_TIMEOUT, resumed(fixture.BROWSER), views]
        with (patch.object(fixture.subprocess, "check_output", side_effect=responses),
              patch.object(fixture.time, "monotonic", side_effect=[0, 1, 91]),
              self.assertRaisesRegex(RuntimeError, "Did not see newTabRootLayout")):
            fixture.launch("emulator-5554", "internal.apk")

    def test_timeout_routed_to_a_different_activity(self):
        responses = ["36", "Success", "Success", f"Status: timeout\nActivity: {fixture.BROWSER}\n"]
        with patch.object(fixture.subprocess, "check_output", side_effect=responses):
            with self.assertRaisesRegex(RuntimeError, "Status: timeout"):
                fixture.launch("emulator-5554", "internal.apk")

    def test_resumed_browser_alone_is_insufficient(self):
        def adb(*args):
            if args[-1] == "activities":
                return "topResumedActivity=" + fixture.BROWSER
            return (f"ACTIVITY {fixture.BROWSER} pid=123\n"
                    "  View{ade G.E...... ........ 0,0-320,280 #7f0b0885 app:id/newTabRootLayout}\n"
                    "  View{ade V.E...... ........ 0,0-0,0 #7f0b0885 app:id/newTabRootLayout}\n"
                    "ACTIVITY other.app/.Other pid=424\n"
                    "  View{ade V.E...... ........ 0,0-320,280 #7f0b0885 app:id/newTabRootLayout}\n")

        with patch.object(fixture.time, "monotonic", side_effect=[0, 91]):
            with self.assertRaisesRegex(RuntimeError, "newTabRootLayout"):
                fixture.await_screen(adb, fixture.BROWSER)
