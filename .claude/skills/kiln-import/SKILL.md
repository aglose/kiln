---
name: kiln-import
description: Move an Android project from Gradle to the Kiln engine, which builds without Gradle, and say what is still missing. Use when someone wants to replace Gradle with Kiln or to try the engine in engine/, not when they want Gradle itself to be faster (that is kiln-spike).
---
# Build a project without Gradle

The engine in `engine/` builds debug and release APKs and app bundles and runs unit tests without Gradle. Tests on a device and lint are not there yet, so the Gradle files stay. Kiln only adds files named `kiln.xdl` and `kiln.lock` and the ignored folder `.kiln/`.

You need: a project that its own Gradle builds on this machine, a JDK 17 or newer in `JAVA_HOME`, `ANDROID_HOME`, Rust (`cargo`), and disk for a second copy of the project's libraries.

1. **Get the program.** `cargo build --release --manifest-path KILN/engine/Cargo.toml`. The result is one file, `KILN/engine/target/release/kiln`; copy it anywhere.
2. **Work on a branch**, or on a copy of the project.
3. **Move.** In the project: `kiln import` (`--variant demoDebug` for another variant than Gradle's default). It runs the project's Gradle once, writes the build files, finds every library by itself and compares each class path with Gradle's.
   - "Kiln takes the same as Gradle": go on.
   - A list of differences: each line says what Kiln would do otherwise. Fix it in the `kiln.xdl` files if the language has words for it, delete `kiln.lock`, and run `kiln import --model .kiln/gradle.json`, which does not start Gradle again.
   - The check does not see everything. Go through "Silent gaps" in `engine/GAPS.md` and look for each in the project: JUnit 5, keep rules in `defaultConfig` or flavors, placeholders of flavors, `packaging.jniLibs`, plugins in `build-logic`. Report what you find.
   - After a refusal the files are there and `kiln build` works without a warning. Do not take that for a success.
   - What is left needs the person's decision. `--accept-gaps` goes on, and every build then names the differences. Do not accept them on your own.
4. **Build.** `kiln build`. The first build on a machine converts every library once and takes minutes; later ones do not.
5. **Compare the apps.** Start both, or compare the entries of the two APKs. Report differences; do not explain them away.
6. **Build the release**, if the project has one: `kiln build --variant release`, and with `--bundle` for the `.aab` that Google Play takes. Compare `r8/configuration.txt` and `mapping.txt` in `.kiln/release/app/` with Gradle's in `app/build/outputs/mapping/`: the same rules, the same classes kept. Then start the app and use it, because R8's mistakes only show there. The key's passwords come from `{ env "NAME" }`.
7. **Run the tests.** `./gradlew testDebugUnitTest --continue` (with the project's variant), then `kiln test`. Compare names and results, not only the numbers: Gradle's are in `*/build/test-results`, Kiln's in `.kiln/<variant>/**/results`, both as JUnit XML. A test that fails with both is not Kiln's; report every other difference. `kiln test :module --only Class.method --json` gives an agent one test and its failure with file and line.
8. **Measure**, with the same edit for both tools, nothing else running, at least three rounds, the middle value: no change, a change inside a function, a new function, a clean build. Report where Kiln is slower first.

`kiln show :module` prints every value in effect and the line it comes from. `kiln edit` changes build files and refuses to add an error. All commands have `--json`.

Never put a password in a `kiln.xdl`: write `{ env "NAME" }` or `{ localProperty "NAME" }`. Constants whose value stands in no build file are imported by name only, because they may be secret.
