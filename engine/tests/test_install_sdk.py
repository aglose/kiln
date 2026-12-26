import subprocess
import unittest
from unittest.mock import patch

from install_sdk import install


@patch.dict("os.environ", {"ANDROID_HOME": "/sdk"})
@patch("install_sdk.time.sleep")
@patch("install_sdk.subprocess.run")
class InstallSdk(unittest.TestCase):
    def test_retry_keeps_the_exact_package_versions(self, run, sleep):
        run.side_effect = [subprocess.CompletedProcess([], status) for status in (1, 0)]
        packages = ["ndk;28.2.13676358", "build-tools;36.0.0"]
        install(packages)
        self.assertEqual(run.call_count, 2)
        for call in run.call_args_list:
            self.assertEqual(list(map(str, call.args[0])), ["/sdk/cmdline-tools/latest/bin/sdkmanager", *packages])
        sleep.assert_called_once_with(5)

    def test_failed_installation_still_fails_the_job(self, run, sleep):
        run.return_value = subprocess.CompletedProcess([], 1)
        with self.assertRaises(subprocess.CalledProcessError):
            install(["ndk;28.2.13676358"])
        self.assertEqual(run.call_count, 3)
        self.assertEqual(sleep.call_count, 2)
