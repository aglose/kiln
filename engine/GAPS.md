# What is missing before Kiln can replace Gradle

This is about the engine, which builds without Gradle. The limits of Kiln as a companion to Gradle are in [../GAPS.md](../GAPS.md).

**State on 24 December 2026.** Debug builds, release builds, app bundles and unit tests run without Gradle. Three projects were used: a small app, Now in Android (36 build files) and DuckDuckGo (214 modules). For DuckDuckGo only the debug build of one variant, `playDebug`, was tried.

**Gradle is still needed for** the move itself, Android Studio, lint, tests on a device, and publishing. So a team can try Kiln beside Gradle today, but cannot delete its Gradle files yet.

How a gap shows itself:

- **Stops**: Kiln refuses and says why.
- **Named**: `kiln import` lists it and ends with an error. Only with `--accept-gaps` does every later build name it too.
- **Silent**: nobody is told. These are the dangerous ones.

Most of this was found by reading the code, not by building a project that has the problem.

## 0. Silent gaps: close these first

**In the check itself**

- **A refused import can still be built.** `kiln import` writes `kiln.xdl` and `kiln.lock` before it refuses. A `kiln build` after that works and says nothing about the differences.
- **Only part of the settings is compared.** Class paths, sources, the app's id and versions, constants, signing file, unknown plugins and the features of section 3 are. Carried over once but never compared: `minify`, `shrinkResources`, keep rules, `debuggable`, `compileSdk`, Java and Kotlin targets, compiler arguments, packaging rules, desugaring, features such as Compose or Hilt, and test settings. If Gradle's files change during a trial, Kiln does not notice, not even for the settings that it compares, until someone runs `kiln import` again.
- **Only the imported variant is compared.** `kiln build --variant release` after importing `debug` was never checked, and nothing says so.
- **Plugins without a package name count as known.** That is usual in `build-logic`. The same holds for all plugins of Gradle and Android, and for plugins of the root project.

**In the app**

- **Keep rules** in `defaultConfig { proguardFiles }` or in a flavor are not read, nor are `consumerProguardFiles` of a build type or flavor. A shrunk release can then crash.
- **Placeholders of a flavor** are not read. Only names are compared, so a flavor that overrides a map key gets the default one.
- **`packaging.jniLibs`**: `excludes`, `pickFirsts` and `keepDebugSymbols` are not read.
- **What a task generates**: sources, resources or services that a task or Android's Variant API adds are missing, unless their files are there during the import. Changes to finished classes are missing too.
- **Compiler settings**: Kotlin's `languageVersion`, `progressive`, `jvmDefault` and `moduleName`, Java's own arguments and `release`, compiler plugins added by hand, and Compose options other than stability files.
- **Signing**: only the key store's file is compared, not the alias or the switches for v1 to v4.
- **Java toolchains** are not read. Kiln uses `JAVA_HOME`.

**In tests**

- **JUnit 5 tests are not found, and `kiln test` reports success.** In a module that mixes both, only the JUnit 4 tests run.
- Filters, categories, `forkEvery` and environment variables of tests are not read.

## 1. What a team would miss every day

| Gap | How it shows | What closes it |
|---|---|---|
| **Android Studio** knows only Gradle | nothing to run | `kiln studio`, which writes a small Gradle project with modules, folders and libraries for the editor. It is only an idea in the design so far. Compose Preview is the doubtful part |
| **Install and run on a device** | no command | `kiln run`: `adb install` and start |
| **Tests on a device** (`src/androidTest`) | no command; the libraries for them are read and locked | build the test APK, install both, run them, write JUnit XML |
| **Lint**, and `lintVital` before a release | no command. Gradle's release builds run `lintVital` by themselves, Kiln's do not | run Android's lint in the worker, with the same baseline and `lintChecks` |
| **Format and static checks** (Spotless, detekt, ktlint) | no command. Spotless is mentioned once at the import, the others are named | they have programs of their own; a recipe for CI |
| **Publishing a library**, uploading to Play, Baseline Profile generation | no command | after the first four |

## 2. Speed: large apps are not where they should be

DuckDuckGo, one machine with 4 cores and 16 GB, nothing else running, libraries already downloaded and converted.

| | Gradle | Kiln |
|---|---|---|
| Clean, nothing running (one run each) | 485 s, 11.6 GB | 456 s, 4.9 GB |
| The same with `KILN_HEAP=6g` instead of 3g (one run) | | 408 s, 8.1 GB |
| No change (three times) | 4.7 to 5.6 s | 0.7 to 0.8 s |
| A line in a function of `duckchat-impl` (rounds 2 and 3) | 23 and 20 s | 20 and 23 s |
| A line in a function of `app` (rounds 2 and 3) | **70 and 64 s** | 76 and 84 s |
| A line in a function of `common-utils` (rounds 2 and 3) | 56 and 51 s | 49 and 51 s |
| The first such edit with processes that just started: `duckchat-impl`, `app` | 94 and 111 s | 58 and 137 s |
| Most memory during the edits | 13.1 GB | 5.0 GB |

In each round the three edits followed one another, and each build also took back the edit before. The time for `common-utils` therefore contains the app module once more. The clean runs are too few to tell a difference of 6 %: other Kiln runs took between 365 and 456 s.

So Kiln needs less than half the memory and is at once ready if nothing changed, but **for changes in a large app it is not faster than Gradle, and in the app module it is slower**. The small app and Now in Android, where Kiln was at least twice as fast on almost every edit, do not show this.

- **The app module's Kotlin step** took 174 of the 456 s of a clean build and 45 s after an edit, on one thread. Most of the time when we looked it was Metro, which checks the dependencies of the whole app. Its code generators took another 33 s after an edit. *Closing it: find out what Metro and KSP can reuse from the last build, run the generators only for changed files (Kiln runs all of them again), and measure where Gradle is faster in this step.*
- **Memory was almost full** during that step: with twice as much, a clean build took 48 s less. *Closing it: choose the size by the size of the project.*

## 3. What Kiln cannot build

| Gap | How it shows |
|---|---|
| kapt, and annotation processors for Java | named |
| Data binding, AIDL, RenderScript, prefab, ML model binding | named |
| `resValues`, `abiFilters` outside CMake, APK splits, `noCompress`, language filters, `generateLocaleConfig` | named |
| Feature modules | stops, with a misleading message |
| Asset packs | named |
| `ndk-build` | named; only CMake works |
| Other plugins with a package name | named, with the modules that use them. There is no way yet to add a step of one's own |
| Tasks and code in build scripts | **silent**, unless they change a value that Kiln compares |
| Libraries for one full variant (`demoDebugImplementation`), `compileOnlyApi` | stops |
| Configurations of one's own | mentioned once at the import |
| Flavors with their own `applicationId`, version, `targetSdk` or signing | named, for the imported variant |
| `-SNAPSHOT` libraries | stops |
| Component metadata rules | a class path that differs is named |
| Builds made of several builds (`includeBuild`) | stops when the app uses a module of another build; untested |
| An APK with `minSdk` below 24, which needs the old signature | stops, but only at the end of the build |
| Projects without an application, or whose application is the root project | stops |
| `src/testFixtures` | its own libraries stop the import; a test that uses fixtures does not see them |
| Annotation processors for tests | mentioned once at the import |
| More than 65,534 files or 4 GB in an archive, JCEKS key stores | stops |
| Kotlin Multiplatform | untested |

## 4. Where the app differs from Gradle's

- **The version of the Android plugin.** Kiln follows 9.3.2 and brings its own R8. A project with another version is told so. DuckDuckGo uses 9.5.3: 41,434 of 41,618 class files are the same byte for byte, but after the dex step many methods differ. The older R8 may explain that; it is not proven. *Closing it: let the project choose the version of R8, then compare again.*
- **Kotlin's module names** for modules without Android, from Kotlin 2.4 on: `api` instead of `root:api`. It is visible only in metadata and in the names of `internal` functions. Two modules with the same last name get the same module name.
- **More dex files in debug builds**: 403 instead of 38 for DuckDuckGo, because each library is converted alone and not merged. Whether the app starts more slowly was not measured.
- **Crash reports**: `mapping.txt` is not sent to Crashlytics (each release build says so), symbols of native code are not either (**silent**), and `mapping.txt` lacks the lines with which Compose explains shrunk composables (**silent**).
- **Debug information stays in native libraries** (**silent**). Gradle strips it if the NDK is there; for DuckDuckGo both packed the same files.
- **Bundles**: the list of libraries does not say which library brought another one along.
- **`.dm` files** with the baseline profile for `adb install` are not made.

## 5. What was not tried

- The release build, the tests and the other variants of DuckDuckGo.
- Whether DuckDuckGo's app starts. Its APK passes Android's checks of signature and alignment. On an emulator without hardware acceleration it was installed and its code ran without a crash, but Android stopped it for answering too slowly, before a first screen was seen. Gradle's APK was not tried there.
- Real devices. The small app and Now in Android ran only on an emulator without pictures.
- macOS. Windows does not work.
- A company's network: mirrors, logins and proxies are supported by tests, not by experience.
- More than one large project. Element X and Thunderbird, which is made of several builds, are next.
- Kiln on CI for a large project. In this repository CI builds only the small example.

## 6. The first hour with Kiln

- **The move needs a working Gradle build**, and for DuckDuckGo about 4.5 GB of memory while Gradle reads the project (31 to 61 s).
- **The first build on a machine converts every library** and takes much longer than later ones. A shared store for CI is described, not built.
- **Missing parts of the Android SDK** are named with the command that installs them for CMake and the NDK; Kiln does not download them.
- **New versions of Kiln can make `kiln.lock` out of date.** `kiln build` renews it; with `--locked` it stops and asks for `kiln lock`.
- **No finished download yet for the engine**: it is built with `cargo`.

## In which order

1. **Close section 0**: stop or name instead of staying silent. Without it nobody can trust a comparison. First JUnit 5, the refused import, keep rules and placeholders.
2. **Run on a device, tests on a device, lint.** With these, CI can do without Gradle.
3. **The app module's Kotlin step in large apps**, the largest part of the time.
4. **R8 and D8 in the project's version.**
5. **Element X and Thunderbird**, to find what these three projects did not show.
6. **Android Studio.** Until then the Gradle files stay, and `kiln import` has to keep both in step.
