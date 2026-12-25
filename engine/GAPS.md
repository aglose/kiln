# What is missing before Kiln can replace Gradle

This is about the engine, which builds without Gradle. The limits of Kiln as a companion to Gradle are in [../GAPS.md](../GAPS.md).

## Current priorities

**CI comes first.** A team should be able to download Kiln, compare an import with Gradle, build and test on fresh runners, and trust the result after an edit. Every other gap below remains in scope except **Android Studio integration and Windows support**, which are deferred for now. Keep Gradle files available for the editor and for work the engine cannot yet reproduce.

### CI coverage and remaining work

| Check | What it verifies | What remains |
|---|---|---|
| [Engine at scale](../.github/workflows/engine-scale.yml) | A generated 201-module Android app builds from an empty store. A second runner rebuilds offline, checks the unsigned APK byte for byte, makes an edit and compares the result with a clean rebuild. | Weekly and manual runs compare an edited internal DuckDuckGo APK with a clean offline build and count library dex conversions reused across runs. Verify those counts on fresh runners. |
| [DuckDuckGo comparison](tests/duckduckgo.py) | CI compares four original variants across 206 modules and enforces the three asset diagnostics. [Two migrated debug builds](tests/duckduckgo_build.py) verify APKs, offline reuse, an asset edit and JUnit results against Gradle across six modules on JDK 21. | Handle imperative generators like unmodified `copyConfigPatches` directly (declarative `Copy`/`Sync` tasks, property-selected `generatedAssets`, and `buildConfig { assetNames }` are now supported). |
| [Release builds](../.github/workflows/engine-release.yml) | CI verified both pinned DuckDuckGo releases against Gradle, including decoded manifests, native libraries, compression, shrinker reports, normalized dex, resources and baseline profiles. | Repeat the comparisons on newer DuckDuckGo revisions. |
| [Element X comparison](../.github/workflows/engine-element.yml) | The `fdroidDebug` comparison verifies 270 modules, the pinned Matrix SDK, four class paths, per-ABI `versionCodeOffsets`, SQLDelight 2.4.1, Licensee 1.14.1 asset generation (369 records), and 7 remaining blocking diagnostics (down from 18). The SDK is a third-party nightly download. | Resolve the remaining 7 differences (`PaparazziPlugin` and 6 Element convention plugins) and compare a full build. |
| [Android instrumentation](../.github/workflows/engine-device.yml) | AndroidJUnitRunner on headless Android 14 and 16 emulators checks passing, ignored and deliberately failing tests, selection, prebuilt helper APKs and JUnit XML, and now wires `--suite all` to include Maven/project helpers, library `androidTest`, and standalone `com.android.test` (live CI run pending; local assemble-only checks pass). | Larger apps, physical devices, live CI verification of the extended emulator suite, managed devices and Orchestrator. |
| [Engine downloads](BINARIES.md) | Linux x64 and macOS arm64 archives include the version and commit. CI verifies contents, sorted `SHA256SUMS.txt` bundles, extracted CLIs, and optional GPG/Cosign detached signatures (`verify_archive.py`), with secret-gated macOS codesign/notarization in `engine-binaries.yml`. A manual job can attach archives, checksums and signatures to an existing tagged draft. | Publish a verified release with live signing and macOS notarization secrets configured. |
| [Regression suite](../.github/workflows/test.yml) | Rust tests, Gradle task inspection, APK and bundle checks, unit tests, lint and incremental rebuilds. | Broader lint and static analysis coverage. |

In a local two-workspace check, the restored APK matched the cold build. The next build ran zero steps. A Java method edit ran three steps and matched a clean rebuild byte for byte. The generated project measures behavior at scale. The DuckDuckGo job also checks real APKs in separate temporary migrations. The [Android 16 launch check](tests/duckduckgo_launch.py) requires the internal app to reach onboarding and show a new tab after a restart with the internal benchmark flags. See [the CI guide](CI.md) to reproduce the checks.

**State on 24 December 2026.** Debug builds, release builds, app bundles, unit tests and application tests on a connected device run without Gradle. The projects tried include a small app, Now in Android, DuckDuckGo and an import of Element X. On macOS at DuckDuckGo `ab60c8c9` (206 modules), the Play debug and release, F-Droid release and internal debug variants were compared at import. Only the earlier temporary `playDebug` copy used `--accept-gaps`. Its APK passed signature and alignment checks. On a headless Android 14 emulator, both Gradle's APK and the one installed by `kiln run` reached the same onboarding screen.

**Gradle is still needed for** the move itself, Android Studio, managed device provisioning, Orchestrator, remote Maven publishing and Play uploads. So a team can try Kiln beside Gradle today, but cannot delete its Gradle files yet.

How a gap shows itself:

- **Stops**: Kiln refuses and says why.
- **Named**: `kiln import` lists it and ends with an error. Only with `--accept-gaps` does every later build name it too.
- **Silent**: nobody is told. These are the dangerous ones.

Most of this was found by reading the code, not by building a project that has the problem.

## 0. What the comparison can still miss

**A refused import blocks builds, tests, installation and relocking.** The files stay editable. Run `kiln import` again to check them. Only a successful comparison or an explicit `--accept-gaps` clears the refusal. The lock records the last compared variant and a digest of Gradle build inputs. Building another variant or changing those inputs gives a warning by default. Set `KILN_STRICT_IMPORT=1` on CI to reject those differences and previously accepted gaps. Old models without a digest cannot establish freshness.

**What was checked on DuckDuckGo.** On JDK 21, the application compile and runtime class paths matched Gradle in order for all four imports. Some compiler and test class paths still differ in order. Gradle disables `fdroidDebug`. Kiln now skips disabled combinations during selection and reports missing application class paths in saved models.

| Variant | Compile entries | Runtime entries |
|---|---:|---:|
| `playDebug` | 343 | 410 |
| `playRelease` | 329 | 393 |
| `fdroidRelease` | 329 | 373 |
| `internalDebug` | 361 | 434 |

**Three diagnostics still block each unmodified import.** The `:privacy-config-internal` module registers a generated assets directory, adds an action to `copyConfigPatches` and wires the task to `preBuild`. The action reads project or local settings and copies selected JSON files. Kiln now supports deterministic and property-selected `generatedAssets` rules (`fromList { localProperty ... }` + `sourceDir`), derived `buildConfig { assetNames }`, import freshness binding for consumed asset properties, and declarative `main`-only, `onlyIf`-free `Copy`/`Sync` tasks (`generated_assets.py`), but unmodified `copyConfigPatches` still blocks because it is imperative. The internal app reaches this module at runtime. It is absent from the Play debug runtime class path. The imports also preserved the app’s test fork setting, lint baseline and unsigned release setting. No additional gaps were accepted.

**Two temporary debug migrations.** At the pinned revision, the build check runs Gradle’s original task in a fresh clone, verifies the generated files and moves those inputs into the conventional assets directory (or deterministic `generatedAssets` copy rules). It replaces only the reviewed generator in that clone. `playDebug` has no patches. `internalDebug` uses two synthetic files and preserves their order in `BuildConfig`. Both imported with zero blocking differences under strict mode on macOS. Both APKs passed signature and alignment checks and contained the four expected native architectures. Unchanged offline builds ran zero of 1,987 and 2,141 steps respectively and preserved each APK’s checksum. On JDK 21, [PR #28](https://github.com/aglose/kiln/pull/28) matched Gradle’s JUnit results and verified warm reuse for 35 tests across five modules on `playDebug` and 51 across six on `internalDebug`, including 16 in `:privacy-config-internal`. Editing a patch ran only the APK step. Reverting the edit restored the original checksum. A clean installation of `internalDebug` reached `OnboardingActivity` on a headless Android 16 emulator. This is a snapshot of fixed inputs. It cannot follow subsequent changes to patch settings or execute arbitrary Gradle tasks.

**Edited internal APK on macOS.** The edited APK matched a clean offline build byte for byte. Both cold builds converted 245 external libraries. An older local cache supplied none of them, triggering the new cache check. A second workspace using the current store ran zero external dex conversions. After restoring tracked JavaScript files omitted from that temporary copy, only packaging reran and the result matched the other two APKs. Hosted cache reuse still needs verification.

**Unsigned releases on macOS.** At the same pinned revision both temporary migrations imported under strict mode, ran fatal lint checks and built unsigned APKs. Both reported version code `53070000`, minimum API 28 and target API 36. The decoded manifests matched Gradle after removing source line numbers. All 42 native libraries matched byte for byte in each variant.

| Gradle and Kiln agreed on | F-Droid | Play |
|---|---:|---:|
| Non-dex entry names and compression methods | 3,559 | 3,721 |
| Original class names in the final mapping | 52,989 | 57,143 |
| Compose stack trace entries | 3,374 | 3,374 |
| Normalized R8 rules | 547 | 604 |
| R8 seeds | 77,171 | 81,334 |

The locked offline rebuilds ran zero of 1,510 planned steps for F-Droid and zero of 1,559 for Play. Both preserved the APK and lockfile checksums. Fatal SDK lint still ran separately.

The first F-Droid build exposed missing Compose metadata and 114 differences in Java resource compression. The local comparison above used the new mapping worker on the existing F-Droid classes and repackaged both builds with the updated APK writer. Non-dex compression methods then matched for every entry. The Play build ran the mapping step itself. In [PR #28](https://github.com/aglose/kiln/pull/28), the [release workflow](../.github/workflows/engine-release.yml) rebuilt `fdroidRelease` and `playRelease` from scratch. Both matched Gradle with zero differences in normalized Baksmali dex, `resources.arsc` values, binary XML, and the structure of Profgen baseline profiles and `.dm` sidecars.

The three modules that declare the Orchestrator helper still receive a shared advisory, and `kiln device-test` refuses `androidx.test:orchestrator` before locking or running. Non-Orchestrator Maven APK helpers (resolved transitively under `[helpers ...]`, refusing non-APK artifacts) and project helper APKs are now supported alongside local files. Selecting Orchestrator as the runner still blocks import.

Fulladle 0.21.0 and refreshVersions 0.60.5 produce advisories when Kiln recognizes the reviewed plugin JARs, the version rules are supported and their tasks are outside the inspected build graph. Wiring those tasks into the app restored both blocking diagnostics in a local check. Keep Gradle for remote test orchestration and version updates.

**What the check covers.** In addition to class paths it checks the selected variant's app identity, build settings, keep rules, manifest placeholders, signing file, alias and explicit signing switches. It checks compiler targets, options, known features, packaging and test settings (including `testFixtures`, JUnit name filters, `@Category` and `@Tag`), and names unknown plugins, including those of the root and those without a package. Changes to the environment, separate toolchains and unsupported compiler options are reported. Values that may be private are omitted from the new diagnostics.

**Still silent in some cases**

- Gradle scripts can read arbitrary files, environment variables and services. The digest covers conventional project and module scripts, catalogs, Gradle properties and common build logic folders. It cannot track all script inputs or changes to installed tools. Reimport after changing them.
- A task can change classes after compilation or add outputs outside the source directories Gradle exposes. Kiln checks directories registered through the Android Variant API even when absent on disk. The import now inspects selected compile, resource, dex, shrink and packaging tasks for extra actions, unknown prerequisites, finalizers, disabled tasks and ASM instrumentation. It follows prerequisites and finalizers across projects in the same Gradle build. Gradle fixtures confirmed that an added compiler action, a bytecode task and two actions behind a lifecycle task were reported without running them. A separate fixture checks a task-only project reached through the app’s prerequisites and finalizers. Custom work hidden inside standard task types, included builds or plugins can still escape detection.
- Kiln compares Compose, serialization, Parcelize and Metro compiler JARs with locked checksums and verifies the corresponding features and Gradle plugin packages. Supporting libraries and Kotlin scripting JARs outside the lock rely on Gradle cache coordinates and registered providers. Options Gradle hides can still escape comparison. Default signing switches and settings unavailable through the project's plugin version may escape the check.
- The check covers one variant at a time. It does not compare the finished APK or prove that the app starts.

## 1. What a team would miss every day

| Gap | How it shows | What closes it |
|---|---|---|
| **Tests on a device** (`src/androidTest`) | `kiln device-test` builds, installs and runs application, library (`src/androidTest`), and standalone `com.android.test` tests (both `selfInstrumenting` modes) with local, Maven, and project helper APKs, and writes JUnit XML; `engine-device.yml` now runs `--suite all` on headless Android 14 and 16 emulators (live CI verification pending) | Managed device provisioning, Orchestrator, and larger apps |
| **Lint parity** | `kiln lint` runs SDK lint, partitioning compatible libraries into the app's combined report while isolating modules with separate baselines, `lint.xml`, custom rule JARs, or differing policies/formats. Imported `checkReleaseBuilds` runs fatal checks before packaging. | Inspect dynamic feature modules in `kiln lint`, compare rule compatibility across more real projects, and Gradle build-script lint checks. |
| **Format and static checks** (Spotless, detekt, ktlint) | `kiln check-style` (`--fix`) and `kiln format` run locked `ktlint` 1.x and `detekt` 1.x natively and import standard plugin setups (`static_tools.py`). Spotless is mentioned once at import; unsupported ktlint/detekt options stay with Gradle with an advisory. | Spotless, detekt type-resolution (`classpath`) / `autoCorrect`, and custom ktlint/detekt task extensions (use the [CI recipe](STATIC_CHECKS.md) for those). |
| **Remote publishing**, uploading to Play, Baseline Profile generation | `kiln publish` builds and publishes deterministic JARs/AARs with POMs and `.sha256`/`.md5` sidecars to local Maven repositories (default `~/.m2/repository`, refusing remote URLs; `library_publish.py`). No command for remote Maven repositories, Play uploads or Baseline Profile generation | Remote repository publishing, Play uploads, and Baseline Profile generation |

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

- **The app module's Kotlin step** took 174 of the 456 s of a clean build and 45 s after an edit, on one thread. Most of the time when we looked it was Metro, which checks the dependencies of the whole app. Its code generators took another 33 s after an edit. Kiln now reuses verified KSP outputs for simple typed Kotlin expression-body and block-body edits when all loaded `ServiceLoader` providers are recognized (keeping full source inputs for custom/project processors) and retains one prior result per module for exact undo (`ksp_edits.py`). On a 300-file Room/Metro fixture, median edit time dropped from 2.525 s to 1.772 s. For Metro app edits, Kiln also keeps bounded Kotlin compilation outputs (classes, lookup names, and IC data) in the warm server for exact undo/redo restoration on matching request and dependency bytes, reuses app class descriptions by content hash, and defers Kotlin snapshot path construction to modules that actually compile (`metro_edits.py`). On a 6-module synthetic Metro fixture (`metro_edits.py --files 12 --rounds 1 --check-steps` on macOS), medians were 0.104 s (app body), 0.161 s (app graph file), 0.036 s (app undo, restored), 0.044 s (app redo, restored), 0.123 s (core body), 0.380 s (core ABI), and 0.470 s (core graph), with every edit matching a clean rebuild byte for byte. Neither synthetic fixture establishes a DuckDuckGo speedup. *Closing it: measure incremental KSP reuse and Metro work on DuckDuckGo itself, and find out what Metro can reuse across edits.*
- **Memory was almost full** during that step: with twice as much, a clean build took 48 s less. Kiln now defaults to 6g with at least 200 production modules and 15 GiB of memory, and 3g otherwise. `KILN_HEAP` overrides this choice. The threshold is a heuristic based on this one project.

## 3. What Kiln cannot build

| Gap | How it shows |
|---|---|
| Unsupported `kapt` options (`javacOptions`, `includeCompileClasspath` discovery, processor overrides/caches, or mixed `annotationProcessor` + `kapt`) | named (locked `kapt` and `kaptTest` on Kotlin stubs for JVM and Android, plus Java `annotationProcessor`/`testAnnotationProcessor`, are now supported and verified in `kapt.py` and `aidl_apt.py`) |
| RenderScript, `prefabPublishing`, ML model binding; `dataBinding` with `kapt`, dynamic features, app `enableForTests`, or resource-bearing `testFixtures` | named (AIDL is supported in `aidl_apt.py`; Prefab AAR consumption via `prefab {}` is supported in `native_prefab_ndkbuild.py`; Android Data Binding via `dataBinding {}` is supported across apps and libraries in `data_binding.py`) |
| Density APK splits, per-ABI `versionName` or variant-dependent `versionCode` overrides, `pseudoLocalesEnabled` | named (declarative `splits.abi` with per-ABI `versionCodeOffsets` and `generateLocaleConfig` are now supported end-to-end in `splits_locale.py`) |
| Feature-to-feature dependencies, dynamic feature device tests (`src/androidTest`), dynamic feature `kiln lint`, instant delivery, and texture/device-tier/country-set bundle splits | named or not yet inspected (`dynamicFeature` and `assetPack` modules build into app bundles and install-time packs merge into APKs in `features_assetpacks.py`) |
| Non-standard SQLDelight setups (flavors, multiple databases, custom codegen options, or unrecognized plugin/compiler digests) | named (SQLDelight 2.4.1 Android interface generation with SQLite 3.18 is supported in `sqldelight.py`) |
| Other plugins with a package name | named, with the modules that use them. There is no way yet to add a step of one's own |
| Tasks and code in build scripts | selected task changes are named, other changes may be **silent** (section 0) |
| Configurations of one's own | mentioned once at the import |
| Unpinned / non-unique `-SNAPSHOT` libraries | stops (timestamped `-SNAPSHOT` artifacts pinned by SHA-256 in `kiln.lock` from `maven-metadata.xml` are now supported in `composite_snapshot.py`) |
| Component metadata rules changing attributes, artifact files, or version status | a class path that differs is named (`metadataRules` in root `kiln.xdl` now supports `addDependency`, `removeDependency`, `addCapability`, and `alignGroup` in `static_tools.py`) |
| Composite builds (`includeBuild`) beyond substituted library modules | composite library substitutions (JVM and Android) now import, build, and track build-script freshness in `composite_snapshot.py`; untested on Thunderbird, and other composite build hooks remain open |
| Signing an APK with `minSdk` below 21 | use `unsigned true` and sign externally |
| More than 65,534 files or 4 GB in an archive | stops |
| Kotlin before 2.3 | stops before starting the compiler worker |
| Kotlin Multiplatform | untested |

## 4. Where the app differs from Gradle's

- **The Android plugin.** Fresh imports select the 9.3.2 or 9.5.3 tool versions for AAPT2, manifest merging, D8, L8, R8, profile generation and package metadata. Other plugin versions still produce a diagnostic. The 9.5.3 example built debug and release APKs and a release bundle. A separate release fixture switched versions and matched its clean unsigned APK and bundle byte for byte. This does not establish parity for every plugin feature.
- **DuckDuckGo debug APKs.** With Builder 9.5.3, JDK 21, the proprietary font disabled and all four ABIs, all 41,308 JVM class files compared across 173 modules matched byte for byte. Gradle and Kiln packaged the same 3,632 non-dex entry names. The decoded manifests matched. All 2,157 differing binary XML files matched after ignoring source line numbers. Of 14,262 resource IDs, 155 had reordered attribute entries and one LeakCanary string lacked a trailing space in Kiln.
- **Kotlin module names.** New imports preserve Gradle's module name, including the root prefix of JVM modules. Older files may need `kotlin { moduleName "root:api" }`.
- **More dex files in debug builds.** Kiln converts libraries separately and leaves them separate. DuckDuckGo had 397 dex files with Kiln and 38 with Gradle. Comparing class definitions found 191 names only in Kiln and two only in Gradle, all D8-generated `$$ExternalSynthetic` helpers. Startup time was not measured.
- **Dex instructions.** Of 489,544 methods with code in both APKs, 481,320 had matching `dexdump -d` instructions after ignoring file offsets and pool indexes. Another 7,922 matched after accounting for instruction widths, padding, branch and catch offsets and a paired method/prototype index. The remaining 302 called helpers with different names. Following those calls recursively found 193 pairs of helpers with matching normalized instructions. This check does not cover every byte of switch tables, array payloads or debug data, or prove runtime equivalence.
- **Crash reports.** Kiln warns about missing Crashlytics uploads for mappings and native symbols. Minified Compose releases on Kotlin 2.3.0 and newer (including 2.4.21 and apps where Compose is used only in reachable library modules) get Compose stack trace entries in `mapping.txt` and in the bundle. [The fixture](tests/compose_mapping.py) verifies Kotlin 2.4.21 app releases, Kotlin 2.4.21 and 2.3.0 library-only releases, clean rebuild parity, missing-tool diagnostics, and recovering a deleted mapping without redoing R8.
- **Native libraries.** Kiln imports the packaging NDK, `keepDebugSymbols` and the build type's `debugSymbolLevel`. The APKs for `demoDebug`, `demoRelease` and `fullDebug` matched Gradle’s union of module, flavor and build type ABI filters. With NDK 29, stripped and retained libraries in a fixture matched Gradle byte for byte. So did the separate symbol tables and full debug files in the APK build's ZIP and in the bundle. If the selected NDK is missing, Kiln keeps the libraries intact and warns. Custom `ndkPath` is reported at import. After reimport, the four `playDebug` copies of `libhttps-bloom-lib.so` still differed before stripping. After installing packaging NDK 28.2.13676358, all four libraries from Kiln’s APK matched the corresponding Gradle libraries stripped with that NDK’s `llvm-strip --strip-unneeded` byte for byte.
- **Bundles.** New locks record which libraries brought others along. Refresh older locks with `kiln lock` to include these edges. On a Kotlin standard library fixture, the bundle's `dependencies.pb` matched Gradle's byte for byte.
- **Dex metadata and baseline profiles.** Non-debuggable APKs with baseline profiles get two `.dm` files, discover library baseline profiles, and keep app startup profiles separate (`release.py`). `kiln run` selects the Android 9–11 or Android 12+ format. A cold install on headless Android 16 reported `speed-profile` and `install-dm`. Only the API selection and file contents have been checked for Android 9–11.

**Generated resources.** Gradle and Kiln assigned the same IDs and values to six `resValue` entries in both debug and release. The comparison covered escaped string text, colors, booleans, integers, dimensions and overrides from flavors and build types. A separate library fixture compiled against its generated R class and both of its entries matched the APK built by Gradle. Imports still report values that cannot be verified against the selected generation task.

**Signing.** Android SDK Build Tools sign APKs for API 21–23 with v1 and v2. They also sign APKs with JCEKS keys. The fixture checks a debug key, separate key and store passwords, a JCEKS store without a filename extension identifying the format, alignment, repeat builds and a failed password change. API 24 and newer still use v2. The JCEKS fixture also verifies the RSA-signed bundle with `jarsigner`. On JDK 17 and 21, a clean build reproduced the APK and bundle bytes and an incorrect password left both prior files intact. Device tests on actual Android 5 and 6 devices remain unverified.

**Release fixtures.** Two flavors imported without gaps. Android tools reported the same ID, version, target SDK and signature status for each Gradle and Kiln pair. One flavor selected a signing key and its own dependency, the other produced an unsigned APK. A second check matched Gradle's locale selection and storage of uncompressed resources, assets and Java files. CI exercises these settings, default ABI filtering, and clean rebuilds after changing signing and compression.

**Device tests on Android 16.** Import now compares the instrumentation compile and runtime class paths. The DuckDuckGo `playDebug` model included 372 compile entries and 131 runtime entries for the app's tests. The comparison found no new blocking differences. A flavored fixture matched both class paths including order. Its Gradle and Kiln tests passed on the same headless emulator, checking a custom test namespace, a flavor-specific test ID and both inherited and overridden runner arguments.

**Device tests on Android 14.** A flavored Gradle fixture imported without gaps. The same test passed with both builds on the headless emulator, checking the debug application ID and flavor-specific label. In the example, AndroidJUnitRunner reported a passing Kotlin test, an ignored test and an intentional Java failure. Method selection ran only the chosen test. Removing the failing class left the app APK unchanged and both APKs matched a clean rebuild byte for byte. CI checks both a build without a device and live runs on Android 14 and 16. Local integration tests (`device.py`) also verify transitive Maven APK helpers (with non-APK and Orchestrator refusal), project helper APKs, self-instrumenting library `src/androidTest`, standalone `com.android.test` modules (both `selfInstrumenting` modes), `kiln lock --offline`, and clean rebuild byte-for-byte APK parity.

**App and library lint.** The [Gradle comparison](tests/lint_compare.py) matches Gradle 9.9.4 / AGP 9.3.2 on JDK 21: 6 combined `:app`+`:shared` findings (`CheckResult`, `HardcodedText`, `UnusedResources`) and 2 separate `:legacy` findings (`CheckResult`, `ContentDescription`) when `:legacy` has incompatible settings. A library layout referenced only from the app stayed clean. Modules with separate baselines, `lint.xml`, differing custom check JARs, or differing policies/report formats automatically split into isolated reports while compatible libraries remain in the app's combined report (`lint.py`). Gradle alone checked the build scripts.

**Test lint on macOS.** Two test-only JARs defined the same class with different methods annotated `CheckResult`. Separate SDK lint runs reported the correct finding in each test set and left production sources clean. On a large project the extra lint processes may increase CI time.

**Lint check on macOS.** Kiln compiled DuckDuckGo's JVM rule module in a small fixture. A hardcoded color triggered its custom rule. The baseline filtered six errors and five warnings. The installed SDK lint reported skipping two AndroidX lifecycle checks because of an incompatible API. A separate fixture verified that a fatal issue in release resources blocked packaging and left debug unaffected.

On the same `demoDebug` fixture, Gradle and SDK lint both found `HardcodedText` and `UnusedResources`. Originally SDK lint also reported two `MissingVersion` warnings. After Kiln verified both fields in the merged manifest and disabled that specific check for the variant, only the two layout findings remained. Removing the version name in the example re-enabled the check. Gradle alone reported `OldTargetApi`, `AndroidGradlePluginVersion`, three `GradleDependency` warnings and `NotShrinkingResources`.

**Unit test selection and test fixtures.** The Element X comparison matches 39 test processor paths that exclude main KSP dependencies and preserves class file exclusions in 106 modules. [The engine fixture](tests/junit.py) checks JUnit 4 and JUnit Platform file patterns, JUnit name filters (`includeTests`/`excludeTests`), JUnit 4 `@Category` (including subtype/superclass inheritance), JUnit 5 `@Tag` expressions (with framework-mismatch refusals and `forkEvery`), changes to cached test selection, and both JVM and Android `src/testFixtures` (including `androidResources true`, transitive `testFixtures(...)` project and external `*-test-fixtures` capabilities, `-Xfriend-paths`, incremental resource/body/ABI edits, and clean-vs-incremental byte-for-byte `.class` parity).

**Android Data Binding.** [The data binding fixture](tests/data_binding.py) verifies Android Data Binding (`dataBinding {}`) across applications and libraries using AGP's layout processor and `ProcessDataBinding` (including view binding AAR class-list interop, `addKtx`/`addDefaultAdapters`, incremental edits matching clean APKs byte for byte, and 0-gap Gradle 9.9.4 / AGP 9.3.2 parity). As in Gradle without `kapt`, only Java sources can hold `@BindingAdapter` and `@Bindable`, and Kotlin does not see `BR`; combining `dataBinding` with `kapt`, `enableForTests` in applications, `testFixtures` with Android resources, or dynamic features remains strictly refused.

**AIDL, Java annotation processors, and `kapt`.** [The AIDL/APT fixture](tests/aidl_apt.py) verifies app and library AIDL compilation (structured and non-structured parcelables, cross-module `-I` includes, empty stub removal, incremental library edits invalidating dependents, stale cleanup) and Java `annotationProcessor` / `testAnnotationProcessor` with `-A` options (and main/unit/fixtures/device processor path comparison), matching clean APKs and test `.class` files byte for byte. [The `kapt` fixture](tests/kapt.py) verifies locked `kapt` and `kaptTest` annotation processing on Kotlin stubs for JVM and Android modules (including AGP's built-in `com.android.legacy-kapt` separate test path, `correctErrorTypes`, `useBuildCache`, processor arguments, and clean-vs-incremental byte-for-byte parity) while failing closed on unsupported `kapt` options or incomplete models.

**Library-only projects, root modules (`:`), and local Maven publishing.** [The fixture](tests/library_publish.py) verifies projects without an application, root-module `:` JVM/Android libraries and applications, pure-JVM locks omitting Android tools, deterministic JAR/AAR/POM publishing to local Maven repositories (`kiln publish`, defaulting to `~/.m2/repository` and refusing remote URLs) with `.sha256`/`.md5` sidecars, clean byte-for-byte republishing, and a second consumer project resolving the published `file://` JAR and AAR with byte-for-byte APK parity.

**APK ABI splits, per-ABI `versionCodeOffsets`, and `generateLocaleConfig`.** [The fixture](tests/splits_locale.py) verifies declarative `splits.abi` per-ABI and universal APKs (16 KB `.so` alignment, signing, per-ABI `versionCodeOffsets`, matching `abiFilters`, stale split cleanup, unaffected `--bundle` AABs) and `generateLocaleConfig` (`resources.properties` validation, locale discovery across app/modules/AARs, `xml`/`xml-v35` generation, manifest wiring, clean-vs-incremental byte-for-byte parity), plus live Gradle 9.9.4 / AGP 9.3.2 parity and strict refusal of density splits, per-ABI `versionName` or variant-dependent `versionCode` overrides, and `pseudoLocalesEnabled`.

**Prefab AAR native dependencies, `ndk-build`, and CMake incremental safety.** [The Prefab/ndk-build fixture](tests/native_prefab_ndkbuild.py) verifies consuming native C/C++ libraries from Prefab AARs (`prefab {}`) across both CMake (`find_package`) and `ndk-build` (`nativeCode { ndkBuild ... }`, `$(call import-module,prefab/...)`), incremental edits matching clean APKs byte for byte, and live Gradle import parity (keeping `prefabPublishing` strictly named). [The CMake stale-timestamp fixture](tests/cmake_stale.py) verifies per-ABI clean rebuilds whenever changed C/C++ sources or headers have older or equal mtimes (as after `git checkout`), files are added/removed, or CMake scripts change—without mutating user source mtimes—while keeping forward-mtime edits incremental via Ninja.

**Kotlin DSL `.gradle.kts` imports and `file:///` repository URIs.** [The Kotlin DSL fixture](tests/kotlin_dsl_import.py) verifies 0-gap imports of `.gradle.kts` builds across root projects, subprojects, and included builds (verifying Gradle's built-in `KotlinScriptBasePlugin` / `KotlinScriptRootPlugin` against Gradle's distribution JAR while rejecting user spoof plugins and wired `kotlinDslAccessorsReport` tasks) and normalizing single-slash `file:/<abs>` Maven/Ivy repository URIs to `file:///<abs>` while preserving `file:///...` and `file://host/...`.

**Native static checks and Maven `metadataRules`.** [The fixture](tests/static_tools.py) verifies `kiln check-style` (`--fix`) and `kiln format` running locked `ktlint` 1.x and `detekt` 1.x natively (including cached clean passes, custom rule sets/plugins, baselines, and Gradle import parity with advisories for unsupported options), alongside root `metadataRules` (`addDependency`, `removeDependency`, `addCapability`, `alignGroup`) during dependency resolution.

**Dynamic features and asset packs.** [The fixture](tests/features_assetpacks.py) verifies `dynamicFeature` and `assetPack` (`install-time`, `fast-follow`, `on-demand`) modules in debug and minified release app bundles (`--bundle`), install-time asset pack merging into APKs, manifest/resource/R8/native-symbol packaging, and Gradle import parity. `kiln lint` does not yet inspect dynamic feature modules, and dynamic feature device tests remain blocked at import.

**Property-selected generated assets, SQLDelight 2.4.1, and Licensee 1.14.1.** [The generated assets fixture](tests/generated_assets.py) verifies ordered `fromList { localProperty ... }` + `sourceDir` asset selections, derived `buildConfig { assetNames }`, import freshness invalidation when consumed asset properties change, and Gradle copy-task comparison. [The SQLDelight fixture](tests/sqldelight.py) verifies Android Kotlin interface generation with SQLDelight 2.4.1 and SQLite 3.18 (`sqlDelight {}`) and strict refusal of custom or unrecognized compiler inputs. [The Licensee fixture](tests/licensee.py) verifies Licensee 1.14.1 report validation and deterministic asset regeneration from locked variant metadata (requiring reimport when Gradle inputs change).

**Composite builds and pinned Maven snapshots.** [The fixture](tests/composite_snapshot.py) imports a Gradle 9.9.4 composite build substituting JVM (`vendor`) and Android (`../ui`) `includeBuild` libraries alongside a timestamped Maven `-SNAPSHOT`, verifies Gradle classpath parity, incremental JVM/Android edits matching clean APKs byte for byte, build-script freshness tracking across included builds, offline pin stability, rejection of missing/unpinned `maven-metadata.xml`, and clean refresh to a new snapshot build.

**Element X import.** On `608f229d2`, the `fdroidDebug` comparison covered 270 modules in 362 Gradle projects. Kiln reads the Matrix SDK nightly from a release folder with Gradle metadata and no POM, and now supports Ivy `[module]` and dotted/Maven-compatible `[organisation]` release folders with path validation. Preserving Gradle repository filters (including subgroup filters) kept two ComposablePreviewScanner artifacts off JitPack and resolved both checksum mismatches. Online and offline resolution reached the comparison. Preserving an explicit AAR dependency on JNA cleared five file differences. A test configuration that also requested its JAR retained both files. Preserving two test modules’ JVM environment constraints cleared four Guava differences while keeping the Android artifact in the app. Custom artifact names, other file types and multiple artifacts on a single declaration are still reported. The app's Tink substitution now stays in the app, so UnifiedPush unit tests retain their JVM libraries. Declaring Metro's runtime for nightly builds no longer suppresses it in debug. All 465 app runtime entries matched in order and the import reported no blocking class path differences. The Kotlin script importer recognizes a public literal followed by a fixed suffix, constants referenced from the included `plugins` build, project-local debug keystores with verified standard credentials (`debugKeystore`), and live Git branch/revision `BuildConfig` fields (`git :branch` / `git :revision` with conservative Kotlin provider recognition). Values obtained from the environment remain unresolved. The universal APK's version code matches Gradle at `202612030`, and per-ABI `versionCodeOffsets` import alongside matching `abiFilters`. Separate reporting tools (Detekt, ktlint, Dependency-Check, Module Dependency Graph, Firebase App Distribution, and Kover with instrumentation disabled) are verified by plugin class, JAR checksum, and task names/types and reported as advisories when outside the build graph; importing per-ABI `versionCodeOffsets`, SQLDelight 2.4.1, and Licensee 1.14.1 asset generation (regenerating all 369 license records byte for byte) reduced pinned Element X blockers from 18 to 7 (`PaparazziPlugin` and 6 Element convention plugins). No gaps were accepted and no APK was built. Other Ivy layouts and arbitrary repository filters remain open.

## 5. What was not tried

- Running DuckDuckGo’s full test suite or installing its unsigned release builds.
- Navigating through the normal onboarding choices and loading a webpage. The headless Android 16 test verified a visible new tab after a restart with DuckDuckGo’s internal benchmark flags.
- Real devices. The example also launched on the headless Android 14 emulator with `kiln run`.
- A company's network: mirrors, logins and proxies are supported by tests, not by experience.
- Building Element X after import, and importing Thunderbird, which is made of several builds.

## 6. The first hour with Kiln

- **The move needs a working Gradle build**, and for DuckDuckGo about 4.5 GB of memory while Gradle reads the project (31 to 61 s).
- **The first build on a machine converts every library** and takes much longer than later ones. CI transfers selected store entries between jobs in the same run. The Linux binary workflow also caches the public example’s files and conversions across runs.
- **Missing parts of the Android SDK** are named with the command that installs them for CMake and the NDK; Kiln does not download them.
- **New versions of Kiln can make `kiln.lock` out of date.** `kiln build` renews it; with `--locked` it stops and asks for `kiln lock`.
- **Engine downloads** are available as [short-lived CI artifacts](BINARIES.md). The versioned packaging and draft upload workflow still needs a published release.

## In which order

See [ROADMAP.md](../ROADMAP.md) for the unified future work plan (combining these engine gaps, Buck2/Bazel-inspired execution and extensibility upgrades, companion-mode gaps, T-shirt sizing, and approximate LLM cost estimates).

1. **CI reliability and coverage.** Keep clean and incremental results identical, make failures actionable, and extend DuckDuckGo coverage beyond two debug builds and six test modules. Verify reuse across trusted runs on larger projects.
2. **Import correctness and unsupported build steps.** Close silent differences first. Cover generated assets, custom tasks, compiler plugins and the remaining build features in section 3.
3. **Device tests, lint and static analysis.** Check larger apps, test dependencies, rule compatibility and cross-module results on CI.
4. **Release parity and distribution.** Investigate remaining dex and resource differences. Cover crash report uploads, profile generation and publishing.
5. **Large-app performance.** Measure Kotlin, Metro and KSP after edits, then verify any reuse against a clean build.
6. **Broader validation.** Finish the Element X import and try Thunderbird. Check real devices, corporate networks and the remaining first-build issues.

## Deferred for now

- **Android Studio integration.** Gradle still supplies the editor model. The proposed `kiln studio` command and Compose Preview support can wait.
- **Windows support.** The engine currently targets Linux and macOS.
