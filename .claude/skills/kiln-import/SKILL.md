---
name: kiln-import
description: Move an Android project from Gradle to the Kiln engine, which builds without Gradle, and say what is still missing. Use when someone wants to replace Gradle with Kiln or to try the engine in engine/, not when they want Gradle itself to be faster (that is kiln-spike).
---
# Build a project without Gradle

The engine in `engine/` builds debug and release APKs and app bundles and runs unit tests without Gradle. Android SDK lint runs through `kiln lint`. For application tests on a connected device use `kiln device-test`. Keep the Gradle files for Android Studio, unsupported tests and comparisons. Kiln only adds files named `kiln.xdl` and `kiln.lock` and the ignored folder `.kiln/`.

You need: a project that its own Gradle builds on this machine, Kotlin 2.3 or newer, a JDK 17 or newer in `JAVA_HOME`, `ANDROID_HOME`, Rust (`cargo`), and disk for a second copy of the project's libraries.

1. **Get the program.** `cargo build --release --manifest-path KILN/engine/Cargo.toml`. The result is one file, `KILN/engine/target/release/kiln`; copy it anywhere.
2. **Work on a branch**, or on a copy of the project.
3. **Move.** In the project: `kiln import` (`--variant demoDebug` for another variant than Gradle's default). It runs the project's Gradle once, writes the build files, finds every library by itself and compares each class path with Gradle's.
   - "Kiln takes the same as Gradle": go on.
   - A list of differences: each line says what Kiln would do otherwise. Fix it in the `kiln.xdl` files if the language has words for it, delete `kiln.lock`, and run `kiln import --model .kiln/gradle.json`, which does not start Gradle again.
   - A class path that differs because of `dependencies.components` rules in Gradle: write them as `metadataRules` in the root `kiln.xdl`.
   - "keep Gradle's ktlint" or "keep Gradle's detekt": Kiln would not check the same. Leave that check in Gradle, see `engine/STATIC_CHECKS.md`. Without such a line `kiln check-style` replaces it; compare the findings of both once.
   - Check section 0 of `engine/GAPS.md` for custom tasks, changes to compiled classes and other inputs the model may miss. Report what you find.
   - A refused import leaves the files editable and blocks building, testing and relocking. Reimport after fixes. Use a fresh Gradle model if its scripts or the variant changed.
   - What is left needs the person's decision. `--accept-gaps` goes on, and every build then names the differences. Do not accept them on your own.
4. **Build.** `kiln build`. The first build on a machine converts every library once and takes minutes; later ones do not.
5. **Compare the apps.** Start both, or compare the entries of the two APKs. `kiln run --device SERIAL` builds, installs and launches the Kiln APK. Report differences; do not explain them away.
6. **Check lint.** Install Android SDK Command-line Tools (latest). Compare `kiln lint --variant NAME --json` with the same variant in Gradle. Check the baseline, custom checks and any warnings about skipped rules. Imported `lint.checkReleaseBuilds` runs fatal checks before a non-debuggable build. Use `kiln lint --vital --variant NAME` to run those checks separately.
7. **Build the release**, if the project has one. First compare it with `kiln import --variant release`, then run `kiln build --variant release`, and with `--bundle` for the `.aab` that Google Play takes. Compare `r8/configuration.txt` and `mapping.txt` in `.kiln/release/app/` with Gradle's in `app/build/outputs/mapping/`: the same rules, the same classes kept. If Gradle leaves it unsigned, the import uses `unsigned true`. Verify the signature status and use the project's signing process before installing it. Then start the app and use it, because R8's mistakes only show there. The key's passwords come from `{ env "NAME" }`.
8. **Run the tests.** `./gradlew testDebugUnitTest --continue` (with the project's variant), then `kiln test`. Compare names and results, not only the numbers: Gradle's are in `*/build/test-results`, Kiln's in `.kiln/<variant>/**/results`, both as JUnit XML. A test that fails with both is not Kiln's; report every other difference. `kiln test :module --only Class.method --json` gives an agent one test and its failure with file and line.
9. **Compare device tests** when the app has `src/androidTest`. Use an unminified debug variant with minSdk 21 or newer. For API 21–23, install the selected Android SDK Build Tools for v1 and v2 signing. The import compares the test class paths where Gradle exposes them. Check the test ID, namespace, runner and arguments, then run `kiln device-test :app --variant NAME --assemble-only` to lock the test dependencies and build both APKs. With a test device selected, run `kiln device-test :app --variant NAME --locked --device SERIAL`. This installs both APKs. Compare the JUnit XML in `.kiln/<variant>/app@androidTest/results` with Gradle's connected tests on that device. Keep Gradle for Orchestrator, managed device provisioning and standalone test modules.
10. **Measure**, with the same edit for both tools, nothing else running, at least three rounds, the middle value: no change, a change inside a function, a new function, a clean build. Report where Kiln is slower first.

`kiln show :module` prints every value in effect and the line it comes from. `kiln edit` changes build files and refuses to add an error. All commands have `--json`.

Never put a password in a `kiln.xdl`: write `{ env "NAME" }` or `{ localProperty "NAME" }`. Constants whose value stands in no build file are imported by name only, because they may be secret.
