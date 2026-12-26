# Kotlin Multiplatform libraries

A `kmpLibrary` shares Kotlin sources across Android, JVM and Kotlin/Native
compilations. Declare the platforms you ship. Kiln builds the target selected
by a consumer or by one or more `--target` options.

In the root `kiln.xdl` put the compiler version and repositories.

```xdl
project {
  name "example"
  tools { kotlin "2.4.21" }
  repositories [:mavenCentral, :google]
}
```

In `shared/kiln.xdl` declare targets and source-set dependencies.

```xdl
kmpLibrary {
  jvm { java 17 }
  android { namespace "sample.shared", compileSdk 36, minSdk 24 }
  macosArm64 {}
  iosSimulatorArm64 { framework { baseName "Shared", isStatic true } }
  iosArm64 { framework { baseName "Shared" } }
  linuxX64 {}

  serialization {}
  commonMain {
    api ["org.jetbrains.kotlinx:kotlinx-serialization-json:1.9.0"]
    implementation ["org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2"]
  }
  commonTest { implementation ["org.jetbrains.kotlin:kotlin-test"] }
  kotlin { compilerArguments ["-progressive"] }
}
```

A source set can also use `dependencies { ... }` around its lists. Grouping
the targets under `targets { ... }` and the source sets under
`sourceSets { ... }` is optional. `jvm {}` inherits the module's Java version.
The Android block uses the Android library SDK, namespace and build settings.
For API 37.2, write `compileSdk 37, compileSdkMinor 2`. Kiln requires
`platforms/android-37.2/android.jar` and fails if only 37.0 is installed.
The importer checks the boot classpath for the actual KMP Android platform.

In an Android app, Android library or JVM library, add
`dependencies { implementation [:projects.shared] }`. Android selects the
Android target when available and can consume a JVM-only library. A JVM
consumer requires the JVM target. A KMP library can also depend on another
one in `commonMain` or in a platform source set. Declare matching targets
in the dependency.

## Sources and dependencies

Put Kotlin files under `src/<set>/kotlin`. Use `expect` in a shared source
set and provide an `actual` in each platform that inherits it. Each row
starts with `commonMain`, followed by the sets listed in order.

| Target | Additional source sets | Product |
| --- | --- | --- |
| `jvm` | `jvmMain` | JAR |
| `android` | `androidMain` | AAR |
| `macosArm64` | `nativeMain`, `appleMain`, `macosMain`, `macosArm64Main` | KLIB, optional framework |
| `iosSimulatorArm64` | `nativeMain`, `appleMain`, `iosMain`, `iosSimulatorArm64Main` | KLIB, optional framework |
| `iosArm64` | `nativeMain`, `appleMain`, `iosMain`, `iosArm64Main` | KLIB, optional framework |
| `linuxX64` | `nativeMain`, `linuxX64Main` | KLIB |

For [overlapping intermediate source sets](KMP_HIERARCHY.md), declare
`customSourceSets` and explicit `dependsOn` edges. Each platform compiles
only the sources and dependencies reachable from its own leaf.

Use `src/androidMain/res` and `src/androidMain/AndroidManifest.xml` for
Android resources and the library manifest. Tests follow the same hierarchy
with `Test` in place of `Main`, except for `androidUnitTest`. For example,
`commonTest` and `jvmTest` run together. Android unit tests run on the JVM.

Use `api` for dependencies exposed to consumers, `implementation` for
internal dependencies and `compileOnly` for compile-time dependencies.
Native linking also needs the implementation libraries of referenced KLIBs.
Kiln follows the selected target's Gradle Module Metadata redirects and pins
each external file by SHA-256. Native lists in `kiln.lock` are named by
module and target, such as `[klib :shared macosArm64]` and
`[klib :shared@test macosArm64]`. JVM and Android use separate compile and
runtime lists. When both exist, `:shared@jvm` identifies the JVM compilation
internally.

`serialization {}`, `compose {}`, `compilerPlugins` and Kotlin compiler
arguments apply across targets. Choose plugins compatible with each compiler.
Use the normal `tools.ksp` version and `dependencies { ksp [...] }` on the
JVM or Android source set for KSP processors. Kiln runs KSP on the JVM and
Android compilations only.

## Build and test

```sh
kiln lock
kiln build :app
kiln build :desktop
kiln build :shared --target android
kiln build :shared --target jvm
kiln build :shared --target jvm --target android --target iosSimulatorArm64 --klib --locked --json
kiln build :shared --target macosArm64 --steps
kiln build :shared --target iosSimulatorArm64 --framework
kiln test :shared --target android
kiln test :shared --target jvm
kiln test :shared --target macosArm64 --json
kiln build :shared --target macosArm64 --locked --offline
```

Repeat `--target` to build several products of the same module with one
lock and one command. JVM and Android share a build plan in the Android
variant directory. With more than one build thread the native compiler
can run alongside them. Read the `artifacts` list in JSON for output paths.
Test one target at a time.

Without a target, a library build chooses Android when declared, then JVM.
Select native compilations explicitly. With no module, a targeted test run
selects libraries with tests on that target. Native tests run on a matching
host, Apple silicon macOS or x86-64 Linux. Kiln passes `--only` filters to
the native runner, reports counts and exits unsuccessfully on a failure.

Install the Kotlin/Native prebuilt distribution matching `tools.kotlin`.
Kiln looks under `~/.konan/kotlin-native-prebuilt-<os>-<arch>-<version>`,
for example `~/.konan/kotlin-native-prebuilt-macos-aarch64-2.4.21`. To use
another location set `KILN_KONAN_HOME` to the directory containing
`bin/konanc`. A missing distribution stops the build. Apple targets require
Xcode and the corresponding SDK. Provision Kotlin/Native's own LLVM and
platform dependencies before going offline. Kiln's offline flag governs
its repository requests, and the compiler manages its own tool downloads.

Find native products under `.kiln/<target>/<module>/`. A declared framework
links automatically. Use `--klib` to skip all framework links for this
build. It leaves previously linked frameworks untouched. Only consume the
outputs reported by the current command. `--framework` without a block requests a dynamic
framework called `Shared`. Set `isStatic true` for an archive of Mach-O
objects. Add `--variant debug` to a framework build to include Kotlin/Native
debugger support in the link. The KLIB can be reused across these links.
A native compile can be reused when the sources, compiler,
arguments, dependency bytes and previous output still match. Tests execute
again even when their executable is reused.

For framework and native test links, Kiln reads `kotlin.native.binary.gc`
and `kotlin.native.binary.smallBinary` from Gradle properties. For example,
KotlinConf sets `gc=cms` and `smallBinary=true` under that prefix.
Changing either setting invalidates the link and keeps the compiled KLIBs.
Other `kotlin.native.binary.*` properties are not forwarded.

## JVM and Android edits

For a plain Kotlin 2.5.0 library, Kiln can pass changes confined to existing
`src/jvmMain/kotlin` or `src/androidMain/kotlin` files to Kotlin's incremental
compiler. The build reports `KMP platform-only changes`.

When **every** input is a Kotlin file under `src/commonMain/kotlin` and the
target has only the standard common and platform source sets, Kiln can
also pass edits to existing shared files to the incremental compiler.
This path reports `KMP common-only changes`. It excludes paired declarations,
plugins, generators, delegated interfaces and JVM package overrides.
Adding a single platform file disables this path. Otherwise an old platform
class could make an illegal reference in common code compile successfully.

For both paths Kotlin decides which callers need recompilation.
Kiln checks the source list, ordered
classpath snapshots, dependency versions, compiler cache, lookup records
and previous classes first. A missing or changed cache forces a full build.

Shared edits in mixed targets, files containing `expect` or `actual`,
delegated interfaces, plugins and generated code can all require a
whole-target compile.
Eligible Kotlin 2.5.0 targets that always compile in full, including the
KotlinConf shared library, still record Kotlin name lookups but skip the
unused incremental compiler cache and its input snapshots. Kiln continues
to snapshot the output for dependent modules.

Large Compose libraries with verified Kotlin 2.5.0 tools and at least
64 Kotlin files can use two JVM code generation threads in one full
compilation. The compiler key includes this setting. `KILN_THREADS=1`,
custom compiler arguments, unverified plugins and Compose reports or
metrics keep the compiler's configured behavior. If the parallel compiler
reports an internal error, Kiln discards partial output and retries once
in serial. Source errors go straight to the caller.

Run the [edit checks](tests/kmp_leaf.py) with a JDK 21 installation
and Android SDK 36. Benchmark mode warms the server with one edit, times
six more and verifies the final archive against a fresh offline build.

```sh
python3 -u engine/tests/kmp_leaf.py
python3 -u engine/tests/kmp_leaf.py --common-only
python3 -u engine/tests/kmp_leaf.py --benchmark
python3 -u engine/tests/kmp_leaf.py --common-only --benchmark
python3 -u engine/tests/kmp_shared.py --check-backend
```

On 26 December 2026 the [48 timed edits](benchmarks/kmp-platform-edits.json)
used release builds, JBR 21.0.6, a 1 GiB heap and two Kiln threads on an
M4 Pro. The baseline was `0f7de3a`. Each cell gives median CLI milliseconds
for six new method-body edits in a synthetic library with 120 extra data
classes. The second run reversed the order of the two binaries.

| Target | Baseline | Updated | Baseline repeat | Updated repeat |
|---|---:|---:|---:|---:|
| JVM JAR | 1,325.5 | 197.5 | 583 | 143.5 |
| Android AAR | 455 | 128.5 | 471.5 | 196.5 |

For each target all four runs produced the same sequence of archive
hashes. Only the updated builds left the unrelated control class untouched
on every edit. Other builds ran concurrently, and the first JVM baseline
was particularly variable. These times exclude shared-source edits, APK
packaging and application launch.

### Edits to libraries with only common sources

The [common-only runs](benchmarks/kmp-common-edits.json) used the same
machine, heap and thread settings as the platform tests above. The
fixture puts the edited function, caller and 120 extra data classes in
`commonMain`. The table combines two runs in opposite order, for twelve
timed edits per binary per target. Values are median CLI milliseconds
from the recorded samples, each rounded to the nearest millisecond.

| Target | Baseline `21b4348` | Updated |
|---|---:|---:|
| JVM JAR | 379 | 107.5 |
| Android AAR | 384.5 | 107 |

The updated builds left the control class untouched on every edit. The
archive hashes matched the baseline throughout and the final revision
matched a clean build in each run. This synthetic test excludes Compose,
application packaging and launch. Other workloads shared the machine.

### Shared Compose edits

The [Compose fixture](tests/kmp_shared.py) edits a common composable called
by 64 screens. It includes Metro, serialization and platform implementations
of common declarations. The [JAR and AAR results](benchmarks/kmp-shared-compose.json)
matched `21b4348` on the initial build, warmup and three fresh edits per
target. Each timed archive also matched a fresh serial build. The test
rebuilds the last edit with only the thread count changed to check that the
parallel compiler setting affected the key. Other tests ran concurrently,
so use this run to check output parity. See the [KotlinConf APK comparison](KOTLINCONF.md#compare-fresh-kotlin-edits)
for alternating timings on an application.

### Undo and redo

The warm server keeps complete Kotlin results for eligible production KMP
libraries. Only results from full KMP compilations enter this history.
On a matching undo or redo, the Kotlin step reports
`restored previous Kotlin outputs`. A new shared edit in a mixed library
still compiles the whole target so Kotlin can check related `expect` and
`actual` declarations together. An active custom compiler plugin, a source
processor, a custom build step or additional files written by Compose
can prevent reuse. A plugin configured only for tests stays out of the
production invocation. See [the shared memory budget](DESIGN.md) and
[the archive comparison](tests/kmp_incremental.py).

## Native compiler reuse

The project server keeps a Kotlin/Native compiler JVM warm for KLIB
builds on stock 2.4.21 and 2.5.0 distributions. Each changed KLIB still
compiles as a whole. The server discards a failed compiler. Run `kiln stop`
to shut down the worker. Framework links, native test binaries, custom
compiler plugins, `--once` and CI builds use the standalone launcher.

Set `KILN_KONAN_WORKER=off` to disable reuse. With a custom
`KILN_KONAN_HOME`, use `KILN_KONAN_WORKER=on` to request reuse on a
compatible distribution. Launcher overrides such as `JAVA_OPTS` or
`JAVACMD` continue to select the standalone compiler. The
[worker fixture](tests/konan_worker.py) compares warm edits against a
clean standalone compile and checks error recovery and shutdown.

## Compose Multiplatform resources

Use a single resource directory at `src/commonMain/composeResources` for
a KMP library or `src/main/composeResources` for a JVM library. Add the
Compose resource runtime to the library's dependencies. This example uses
the format verified against Compose Multiplatform 1.13.0.

```xdl
kmpLibrary {
  jvm { java 21 }
  android { namespace "sample.ui", compileSdk 36, minSdk 28 }
  iosSimulatorArm64 {}
  compose {}
  composeResources {
    packageOfResClass "sample.generated.resources"
    nameOfResClass "UiRes"
    publicResClass true
  }
  commonMain {
    api ["org.jetbrains.compose.components:components-resources:1.13.0"]
    implementation ["org.jetbrains.compose.runtime:runtime:1.13.0"]
  }
}
```

The package is required. The resource class defaults to `Res` with
internal visibility. Kiln generates Kotlin accessors and collectors for
drawables, fonts, strings, arrays and plurals. Put raw files under
`files/`. Language, region, light/dark and density qualifiers select
alternatives. Unsupported names and duplicate variants fail the build.

The JAR includes `composeResources/<package>/`. The AAR and consuming
Android app use `assets/composeResources/<package>/`. Native builds report
a `composeResources` directory alongside the KLIB or framework. Copy its
contents into the app bundle. This directory includes project dependencies.
Kiln does not collect external native libraries' resources or modify Xcode
projects.

Kiln copies raw files, drawables and fonts in 64 KiB chunks. To check
peak memory on macOS, run this from the repository root with 256 MiB of
temporary space available. The test writes and verifies a 128 MiB file
one block at a time. Without the environment variable it uses 192 KiB.

```sh
KILN_COMPOSE_STRESS=1 cargo test --manifest-path engine/Cargo.toml --locked -j 2 -p kiln --bin kiln \
  --config 'target."cfg(unix)".runner="/usr/bin/time -l"' \
  compose_resources::tests::raw_asset_streaming -- --exact
```

On Apple silicon the test binary used 10,436,608 bytes of peak resident
memory. The runner excludes compilation. In a separate debug harness
calling just the generator with the same asset, peak RSS fell from
136,167,424 to 1,966,080 bytes across three runs per version. All six
copies matched the input. Application packaging has separate memory costs.

The KMP Android target defaults to generating an Android R class for
compatibility with existing Kiln builds. Set `androidResources false`
inside `android {}` for libraries with no Android resources or R class.
An import reads the Android plugin setting. Supplying Android res files
with the switch off fails the build.

Native builds apply the locked Metro compiler plugin and its options
before Compose and serialization. Metro runs in a standalone compiler.
The KLIB records the short module name and KDoc used in Objective-C headers.

## Gradle migration and limits

Run `kiln import` in a working Gradle project. Kiln reads Kotlin Multiplatform
targets, named source sets, dependencies and Apple framework settings. It
compares resolved JVM and Android compile and runtime classpaths and native
KLIBs. Both Android library plugins are recognized. The live fixture uses
`com.android.kotlin.multiplatform.library` with Gradle 9.9.4 and AGP 9.3.3. The hierarchy fixture also checks AGP 9.3.2.
Use `kiln check --gradle` to repeat the comparison. Compose resource
import checks the 1.13.0 plugin, standard generation tasks, explicit
package, visibility and resource class name. Custom task wiring, altered
directories and hot reload still block import.

Custom target names, JS, Wasm, project
cinterop tasks, CocoaPods and custom Compose resource directories are outside
this build path. Import reports unsupported targets and integrations.
Native KSP, device or simulator test execution, XCFramework assembly and
publishing multiplatform metadata are outside the current scope.

Run `python3 -u engine/tests/kmp.py` on an Apple silicon Mac with JDK 21,
Android SDK 36, Kotlin/Native 2.4.21, Xcode, Gradle 9.9.4 and a release
build of Kiln. Set `GRADLE` and `KILN` to override the executable paths.

For a real-project comparison of a JVM JAR, Android AAR and iOS Simulator
KLIB, see [KotlinConf shared library](KOTLINCONF.md).
