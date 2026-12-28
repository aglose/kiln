# Android Test Orchestrator

Android Test Orchestrator runs each application test in a fresh instrumentation process. Use a disposable emulator. Tandoor installs the helpers, app and test APK and leaves them installed, even after a failure. It never uninstalls an existing package to resolve a signing conflict.

## Configure and run

Use an unminified, signed, debuggable application variant with minSdk 21 or newer. In the application's `tandoor.xdl`, merge these settings into the existing blocks.

```xdl
testing {
  device {
    runner "androidx.test.runner.AndroidJUnitRunner"
    orchestrator true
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
tandoor device-test :app --assemble-only
tandoor device-test :app --device emulator-5554 --locked --offline
tandoor device-test :app --device emulator-5554 --locked --offline \
  --only 'example.LoginTest#signIn' --json
```

The first command resolves both AndroidX APKs, updates `tandoor.lock` if needed and builds without adb. Review the lock and keep it with the build files. A helper declaration alone never selects an execution mode. To opt in for one command, pass `--orchestrator` instead of setting `orchestrator true`. Both modes require the direct Maven helper declaration. Tandoor refuses to run or assemble a declared Orchestrator without either opt-in.

The [AndroidX command-line protocol](https://developer.android.com/training/testing/instrumented-tests/androidx-test-libraries/runner#enable-android-test-orchestrator) runs Test Services' `ShellMain` with device shell privileges. Tandoor checks the selected variant's helper list, filenames, SHA-256 values and actual APK bytes against the Google Maven releases of [Orchestrator 1.5.0](https://dl.google.com/dl/android/maven2/androidx/test/orchestrator/1.5.0/orchestrator-1.5.0.apk) and [Test Services 1.5.0](https://dl.google.com/dl/android/maven2/androidx/test/services/test-services/1.5.0/test-services-1.5.0.apk). The second supported pair is Orchestrator 1.6.1 with Test Services 1.6.0. Orchestrator’s POM selects Test Services. Tandoor rejects mixed pairs. Tandoor checks package names and collisions before installing anything. Only these two APKs receive `--force-queryable` on API 30 and newer.

Process isolation preserves on-disk state by default. To **erase app and test package data between tests**, explicitly set `runnerArguments [clearPackageData: "true"]` inside `testing.device`. Use a test device without data you need. Tandoor controls the target component, test discovery and isolation. It rejects overrides, debugging, count-only and coverage modes. Use the ordinary runner for those modes.

The JSON report includes `orchestrator: true` and `helperApks`. For a run, inspect `instrumentation.txt` and `TEST-instrumentation.xml` in `.tandoor/<variant>/app@androidTest/results/`. Failed, empty or incomplete runs exit unsuccessfully. Tandoor never retries by running the tests directly.

## Scope and verification

This mode covers application `src/androidTest` with AndroidJUnitRunner. Gradle’s `testOptions.execution = "ANDROIDX_TEST_ORCHESTRATOR"` imports as `testing { device { orchestrator true } }`. Declare `androidTestUtil("androidx.test:orchestrator:1.5.0")` in Gradle, or select `1.6.1` for the newer pair. Import checks the filenames and SHA-256 hashes of both APKs resolved by Gradle and by Tandoor. Assembly and execution then use Orchestrator automatically. An older model may omit the execution mode. Run a fresh import when migrating.

Keep Gradle for other runners, the legacy `ANDROID_TEST_ORCHESTRATOR` mode, library or standalone orchestration and other helper versions.

With Tandoor on PATH, a JDK, Android platform 36 and Build Tools 36.0.0, run from the repository root.

```sh
python3 -u engine/tests/device_orchestrator.py --gradle /path/to/gradle-9.9.4/bin/gradle
python3 -u engine/tests/device_orchestrator.py --device emulator-5554 --expect-avd tandoor --expect-api 36
```

Both invocations check refusals, the transitive lock and byte-for-byte clean rebuilds. The first also checks Gradle import, automatic assembly and rejection of legacy execution. The second verifies process isolation, a deliberately failing test, an ignored test, method selection and JUnit XML. On a Linux CI worker with KVM, SDK command-line tools, ANDROID_HOME and RUNNER_TEMP, use the existing headless harness.

```sh
SYSTEM_IMAGE='system-images;android-36;google_apis;x86_64' \
  bash engine/tests/headless.sh python3 -u engine/tests/device_orchestrator.py --expect-avd tandoor --expect-api 36
```
