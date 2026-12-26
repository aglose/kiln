# Android Test Orchestrator

Use `kiln device-test :app --orchestrator` to run each application test in a fresh instrumentation process. Use a disposable emulator. Kiln installs the helpers, app and test APK and leaves them installed, even after a failure. It never uninstalls an existing package to resolve a signing conflict.

## Configure and run

Use an unminified, signed, debuggable application variant with minSdk 21 or newer. In the application's `kiln.xdl`, merge these settings into the existing blocks.

```xdl
testing {
  device {
    runner "androidx.test.runner.AndroidJUnitRunner"
    helpers ["androidx.test:orchestrator:1.5.0"]
  }
}
testDependencies {
  device {
    implementation ["androidx.test:runner:1.6.2", "androidx.test.ext:junit:1.2.1"]
  }
}
```

```sh
kiln device-test :app --orchestrator --assemble-only
kiln device-test :app --orchestrator --device emulator-5554 --locked --offline
kiln device-test :app --orchestrator --device emulator-5554 --locked --offline \
  --only 'example.LoginTest#signIn' --json
```

The first command resolves both AndroidX APKs, updates `kiln.lock` if needed and builds without adb. Review the lock and keep it with the build files. A helper declaration alone never selects an execution mode. Kiln refuses to run or assemble a declared Orchestrator without the flag. The flag also requires the direct Maven helper declaration.

The [AndroidX command-line protocol](https://developer.android.com/training/testing/instrumented-tests/androidx-test-libraries/runner#enable-android-test-orchestrator) runs Test Services' `ShellMain` with device shell privileges. Kiln checks the selected variant's helper list, filenames, SHA-256 values and actual APK bytes against the Google Maven releases of [Orchestrator 1.5.0](https://dl.google.com/dl/android/maven2/androidx/test/orchestrator/1.5.0/orchestrator-1.5.0.apk) and [Test Services 1.5.0](https://dl.google.com/dl/android/maven2/androidx/test/services/test-services/1.5.0/test-services-1.5.0.apk). The latter comes from Orchestrator's POM. Kiln checks package names and collisions before installing anything. Only these two APKs receive `--force-queryable` on API 30 and newer.

Process isolation preserves on-disk state by default. To **erase app and test package data between tests**, explicitly set `runnerArguments [clearPackageData: "true"]` inside `testing.device`. Use a test device without data you need. Kiln controls the target component, test discovery and isolation. It rejects overrides, debugging, count-only and coverage modes. Use the ordinary runner for those modes.

The JSON report includes `orchestrator: true` and `helperApks`. For a run, inspect `instrumentation.txt` and `TEST-instrumentation.xml` in `.kiln/<variant>/app@androidTest/results/`. Failed, empty or incomplete runs exit unsuccessfully. Kiln never retries by running the tests directly.

## Scope and verification

This mode covers application `src/androidTest` with AndroidJUnitRunner. Keep Gradle for other runners, library or standalone orchestration, other helper versions and projects that select Orchestrator through Gradle's `testOptions.execution`. The importer can record an `androidTestUtil` helper and advise about the flag. It still blocks an execution setting that the generated build files cannot preserve.

With Kiln on PATH, a JDK, Android platform 36 and Build Tools 36.0.0, run from the repository root.

```sh
python3 -u engine/tests/device_orchestrator.py
python3 -u engine/tests/device_orchestrator.py --device emulator-5554 --expect-avd kiln --expect-api 36
```

The first invocation checks refusals, the transitive lock and byte-for-byte clean rebuilds. The second also verifies process isolation, a deliberately failing test, an ignored test, method selection and JUnit XML. On a Linux CI worker with KVM, SDK command-line tools, ANDROID_HOME and RUNNER_TEMP, use the existing headless harness.

```sh
SYSTEM_IMAGE='system-images;android-36;google_apis;x86_64' \
  bash engine/tests/headless.sh python3 -u engine/tests/device_orchestrator.py --expect-avd kiln --expect-api 36
```
