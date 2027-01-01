# Kotlin Multiplatform libraries

A `kmpLibrary` shares Kotlin sources across Android, JVM and Kotlin/Native
compilations. Declare the platforms you ship. Tandoor builds the target selected
by a consumer or by one or more `--target` options.

In the root `tandoor.xdl` put the compiler version and repositories.

```xdl
project {
  name "example"
  tools { kotlin "2.4.21" }
  repositories [:mavenCentral, :google]
}
```

In `shared/tandoor.xdl` declare targets and source-set dependencies.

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
For API 37.2, write `compileSdk 37, compileSdkMinor 2`. Tandoor requires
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
Tandoor follows the selected target's Gradle Module Metadata redirects and pins
each external file by SHA-256. Native lists in `tandoor.lock` are named by
module and target, such as `[klib :shared macosArm64]` and
`[klib :shared@test macosArm64]`. JVM and Android use separate compile and
runtime lists. When both exist, `:shared@jvm` identifies the JVM compilation
internally.

`serialization {}`, `compose {}`, `compilerPlugins` and Kotlin compiler
arguments apply across targets. Choose plugins compatible with each compiler.
Use the normal `tools.ksp` version and `dependencies { ksp [...] }` on the
JVM or Android source set for KSP processors. Tandoor runs KSP on the JVM and
Android compilations only.

## Build and test

```sh
tandoor lock
tandoor build :app
tandoor build :desktop
tandoor build :shared --target android
tandoor build :shared --target jvm
tandoor build :shared --target jvm --target android --target iosSimulatorArm64 --klib --locked --json
tandoor build :shared --target macosArm64 --steps
tandoor build :shared --target iosSimulatorArm64 --framework
tandoor test :shared --target android
tandoor test :shared --target jvm
tandoor test :shared --target macosArm64 --json
tandoor build :shared --target macosArm64 --locked --offline
```

Repeat `--target` to build several products of the same module with one
lock and one command. JVM and Android share a build plan in the Android
variant directory. With more than one build thread the native compiler
can run alongside them. Read the `artifacts` list in JSON for output paths.
Test one target at a time.

Without a target, a library build chooses Android when declared, then JVM.
Select native compilations explicitly. With no module, a targeted test run
selects libraries with tests on that target. Native tests run on a matching
host, Apple silicon macOS or x86-64 Linux. Tandoor passes `--only` filters to
the native runner, reports counts and exits unsuccessfully on a failure.

### Desktop tests

`tandoor test --target jvm` also runs the tests of a target with another name, such as `jvm("desktop")`, with the
source folders, resources and Skia libraries that the target has. Its test task has settings of its own in `tests`,
which take the place of the module's `testing.unit`.

```xdl
kmpLibrary {
  jvm {
    name "desktop"
    tests {
      parallelForks 4
      heap "1g"
      systemProperties ["java.awt.headless": "true", "app.data": "{tmp}/data", "app.pictures": "build/pictures"]
    }
  }
}
```

Compose draws each frame of a UI test on the processor, in one thread, so a large suite in one process leaves the other
cores idle. [Several processes](DESIGN.md#tests) use them, if the tests keep their files apart. Import takes the
settings from Gradle's `<target>Test` task. The tests run in the module's folder with both, so a folder below it
becomes a relative path. Import reports a path elsewhere, a changed environment and actions such as `doFirst`, because
Tandoor cannot do those. [The fixture](tests/kmp_desktop_tests.py) compares tests, results and pictures with Gradle's.

Install the Kotlin/Native prebuilt distribution matching `tools.kotlin`.
Tandoor looks under `~/.konan/kotlin-native-prebuilt-<os>-<arch>-<version>`,
for example `~/.konan/kotlin-native-prebuilt-macos-aarch64-2.4.21`. To use
another location set `TANDOOR_KONAN_HOME` to the directory containing
`bin/konanc`. A missing distribution stops the build. Apple targets require
Xcode and the corresponding SDK. Provision Kotlin/Native's own LLVM and
platform dependencies before going offline. Tandoor's offline flag governs
its repository requests, and the compiler manages its own tool downloads.

Find native products under `.tandoor/<target>/<module>/`. A declared framework
links automatically. Use `--klib` to skip all framework links for this
build. It leaves previously linked frameworks untouched. Only consume the
outputs reported by the current command. `--framework` without a block requests a dynamic
framework called `Shared`. Set `isStatic true` for an archive of Mach-O
objects. Add `--variant debug` to a framework build to include Kotlin/Native
debugger support in the link. The KLIB can be reused across these links.
A native compile can be reused when the sources, compiler,
arguments, dependency bytes and previous output still match. Tests execute
again even when their executable is reused.

For framework and native test links, Tandoor reads `kotlin.native.binary.gc`
and `kotlin.native.binary.smallBinary` from Gradle properties. For example,
KotlinConf sets `gc=cms` and `smallBinary=true` under that prefix.
Changing either setting invalidates the link and keeps the compiled KLIBs.
Other `kotlin.native.binary.*` properties are not forwarded.

## JVM and Android edits

For a plain Kotlin 2.5.0 library, Tandoor can pass changes confined to existing
`src/jvmMain/kotlin` or `src/androidMain/kotlin` files to Kotlin's incremental
compiler. The build reports `KMP platform-only changes`.

When **every** input is a Kotlin file under `src/commonMain/kotlin` and the
target has only the standard common and platform source sets, Tandoor can
also pass edits to existing shared files to the incremental compiler.
This path reports `KMP common-only changes`. It excludes paired declarations,
plugins, generators, delegated interfaces and JVM package overrides.
Adding a single platform file disables this path. Otherwise an old platform
class could make an illegal reference in common code compile successfully.

For both paths Kotlin decides which callers need recompilation.
Tandoor checks the source list, ordered
classpath snapshots, dependency versions, compiler cache, lookup records
and previous classes first. A missing or changed cache forces a full build.

### Shared edits in a debuggable Android app

The local server can pass Kotlin 2.5.0 changes in a mixed target to the
incremental compiler with metadata for each source set. This keeps platform
declarations out of shared code. Look for `KMP fragment metadata changes`.
The path requires the action cache, the debug build type and known plugins
in a Compose or serialization library. Without Metro, a classpath change
uses Kotlin's snapshot comparison. A skip preserves the last compiled
snapshots so that a later edit still sees any pending difference.

With Metro 1.6.1 and an intermediate source set, the server can recompile a
single edited common file. Look for `verified Metro fragment`. Two kinds of
edit qualify:

- In a file of ordinary top-level functions with no imports, any change to
  these functions. An existing `@Suppress("unused")` is recognized when both
  compiles record `kotlin.Suppress`.
- In other files, the body of a function, a private function, or an import
  that nothing else in the file names. The function may have `@Composable`,
  `@OptIn` and `@Suppress`, and its class may be injected or contributed.

Everything else in the file must stay the same, for example annotations,
constructors, property initializers and signatures. A file with `expect`,
`actual` or `inline` declarations always needs the whole module, as does one
that declares or creates a graph, or provides or binds a dependency.

A change of functions or properties in a dependency takes the same path,
for example another parameter of a function in `:core`. Tandoor then compiles
the common files that looked up a changed name, together with any files edited
at the same time. Every one of them must be a file as above, and must
use the changed names only inside function bodies. The whole target is
compiled if

- a file under a platform source set looked one of them up,
- a property initializer, default argument, annotation, inferred result type
  or import alias in one of the files uses a changed name,
- the name is an operator or another convention, such as `getValue`,
- a class changed too, with its members or constructor, or
- the dependency itself uses Metro.

The package and graph inputs must stay fixed. A pending dependency
change must have already passed the lookup check. The compiler
must report just the requested files and their fresh lookups. A changed declaration
must be a package member with no previous readers anywhere in the target,
including platform plugin reads. A body can change the ABI too: an inferred
type, the first coroutine in a class or the first UI call in a composable.
In these cases Tandoor discards the attempt and compiles the whole target.
The [Metro test](tests/kmp_fragment_metro.py) compares classes, lookup records
and signed APKs with clean builds.

In this configuration every module, including the app and its host tests,
shares one loaded Kotlin compiler with Metro last on its class path. Kotlin
still enables only the plugins named in a module's own arguments.

A change in source membership, a file with `expect` or `actual`, or generated
inputs requires a complete result. Local interface delegation, an unknown
plugin, compiler reports or a damaged cache can also force a whole compile.
The first compiler error or warning discards a partial attempt. Tandoor
recompiles the target and shows only that result's diagnostics. A whole
compile with diagnostics cannot seed a later partial compile.

See the [compiler issues and coverage survey](benchmarks/kmp-fragments.md)
and [tests against clean builds](tests/kmp_fragments.py). One-shot and
release builds stay on the existing path. Whole-target Kotlin 2.5.0 builds
record lookups for consumers without creating an unused incremental cache.

Tandoor leaves the Kotlin backend thread count at the project's setting.
In a mixed Compose library, Kotlin 2.5.0 with `-Xbackend-threads=2`
occasionally produced a 67-byte `CommonKt.class` with no methods and
reported success. A retry on compiler errors cannot catch this.
`TANDOOR_THREADS` still controls how many independent steps Tandoor can run.

Run the [edit checks](tests/kmp_leaf.py) with a JDK 21 installation
and Android SDK 36. Benchmark mode warms the server with one edit, times
six more and verifies the final archive against a fresh offline build.

```sh
python3 -u engine/tests/kmp_leaf.py
python3 -u engine/tests/kmp_leaf.py --common-only
python3 -u engine/tests/kmp_leaf.py --benchmark
python3 -u engine/tests/kmp_leaf.py --common-only --benchmark
python3 -u engine/tests/kmp_shared.py --check-backend
python3 -u engine/tests/kmp_string_edits.py
python3 -u engine/tests/kmp_declaration_edits.py
```

On 26 December 2026 the [48 timed edits](benchmarks/kmp-platform-edits.json)
used release builds, JBR 21.0.6, a 1 GiB heap and two Tandoor threads on an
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
target. Each timed archive also matched a fresh serial build. Later repeated
runs exposed the missing methods described above. The test now checks the
methods and metadata in every archive. It also verifies that changing only
the Tandoor thread budget leaves the compilation up to date. Other tests ran concurrently,
so use this run to check output parity. See the [KotlinConf APK comparison](KOTLINCONF.md#compare-fresh-kotlin-edits)
for alternating timings on an application.

### Repeated edits to a shared string

For targets that normally compile in full, the warm server can compile
just one previously edited file for another change to a plain string in
a function body. Look
for `KMP string edit, compiled one file`. This covers standard Kotlin 2.5.0
libraries with two source sets and known bundled plugins. The source must
be an existing `commonMain/kotlin` file of at most 64 KiB. The remaining
sources, compiler inputs and dependencies must match the saved build.

For debuggable Android applications using the debug build type, a local
server with its action cache enabled keeps one reference per eligible
Compose module in its output directory under `.kmp-edit`. This allows the
next edit to use the same checks after a server restart. The directory
is private to the current user. It contains the last edited source file
(up to 64 KiB) and the corresponding whole compilation's classes and
lookups (up to 64 MiB). Keep it local. Tandoor excludes it from actions
and the application. Removing the directory discards the reference.
An input change outside that file, a damaged copy or a missing lookup
record prevents using it. An isolated compile never replaces the whole
reference. One-shot builds and release builds do not use this directory.

In [five hosted KotlinConf sessions](benchmarks/kotlinconf/restart.md),
the median time for a header preview edit fell from 10.36 to 2.36 s
including packaging. The first edit still took 10.01 s.

Exactly one emitted class may change, and only in the expected runtime
string. Every other emitted class, including nested classes, must match
the whole build byte for byte. Tandoor keeps the complete module metadata and
name lookups, then takes a new Kotlin snapshot. A diagnostic, a new class
or a different instruction triggers a full build. Changes to declarations,
inline functions, string templates and escaped strings also take the full
path. A failed attempt can cost more than going straight to a full build.

To compare two release binaries, first run the shared Compose test above
to populate the local dependency store. The [session benchmark](tests/kmp_edit_sessions.py)
works offline and runs one worker at a time. It uses **12 screens and 64
edits** per session. The backend check above uses 64 screens.

```sh
python3 -Bu engine/tests/kmp_edit_sessions.py /path/to/before/tandoor /path/to/after/tandoor --out results.json
```

Use `--mixed` to add a class and a nested data class to the edited Compose
file. Use `--screens 64` to measure a larger module. The report records which
edits compiled in isolation.

Each session starts a new server, builds the fixture and makes one warmup
edit. The timer covers the CLI call through JSON parsing. The benchmark
injects an unresolved reference after edits 8, 32 and 64. The failed
commands are outside the timings. The next successful edits, including
any full recompilation, stay in the sample. It checks each JAR, snapshot
and lookup record against an empty-output build at the same path.

The [26 December run](benchmarks/kmp-string-edits.json) used release
binaries on a shared M4 Pro with JBR 21.0.6, one Tandoor thread, one JVM
processor and a 640 MiB heap. Eight pairs balanced which binary ran first.
Each column represents 512 fresh edits.

| Measure | Merged main `d8a383f` | Local build |
|---|---:|---:|
| Median CLI time per edit | 165.5 ms | 79.1 ms |
| Mean time for 64 successful edits | 11.82 s | 5.68 s |
| Median worker RSS sampled after each edit | 846 MiB | 671 MiB |

The pooled median fell 52.2%. The geometric mean of the eight within-pair
time ratios implies a 51.8% reduction (95% interval 50.4–53.2%, assuming
independent pairs). The local build compiled one file on 496
edits and the full target on the 16 edits immediately following errors.
All 64 distinct revisions matched the clean references. These timings
cover string edits in this fixture. They exclude app packaging and launch.

With `--mixed --screens 64 --pairs 2`, the [larger fixture](benchmarks/kmp-mixed-edits.json)
gave a median of 393.6 ms on `7597560` and 97.6 ms with sibling verification
across 128 edits per binary. The median fell 75.2%. The two 64-edit
sessions together went from 53.03 s to 14.62 s of successful CLI calls
(72.4% less time). The new path compiled one file for 124 edits. Four
edits following injected errors required a whole build. The median worker
RSS sample fell from 931 to 747 MiB. The host was shared, and two pairs
give limited evidence about timing variability.

### Changed and new declarations

In a JVM library whose sources are all in `commonMain/kotlin`, the warm
server also compiles a changed or added file alone, next to the classes of
the other files. Look for `KMP declaration edit, compiled only` and the
file names. This needs Kotlin 2.5.0, the two standard source sets, no
compiler plugin except serialization, and the complete result of the last
build.

The file may contain ordinary top-level functions and properties only:
no types, annotations, `inline`, `const`, `operator`, `expect`, `actual`,
delegates, accessors or extension properties. Such a declaration can reach
another file by its name alone, as a new overload can. So Tandoor compares
the declarations without their bodies, and searches all other sources for
the names that differ. Every file with such a word is compiled too, and
has to be as plain as the edited one. A type that is not written down
counts as changed.

Tandoor compiles the whole module instead after any diagnostic, for a
deleted file, for the first file of a package, and when the new code uses
serialization or an inline function of the same module. It does the same
where a class file says less than its source: when the new code creates an
annotation or an adapter for a function interface of its own, and when one
of the other files declares a `typealias`, names the parameters of a
function type, as in `(count: Int) -> Unit`, or annotates a type with a
class, as in `@Of(Item::class) Int`.

It adds a new file to the Kotlin module metadata, replaces the lookup
records of the compiled files and repeats the warnings of the others. [The edit checks](tests/kmp_declaration_edits.py) compare
classes, metadata, lookups, snapshot, JAR and warnings with a clean build after each
edit.

After an undo, or an edit that other modules cannot see, Tandoor keeps
Kotlin's snapshot of the classes instead of taking it again. That covers a
string in a function body, and a plain file whose classes still look the
same from outside and have no constant fields.

### Undo and redo

The warm server keeps complete Kotlin results for eligible production KMP
libraries. Full compilations and verified string edits can both be undone.
On a matching undo or redo, the Kotlin step reports
`restored previous Kotlin outputs`. For whole-target Kotlin 2.5.0 builds,
this also works after a compilation error when the restored inputs exactly
match a saved result. Tandoor restores the classes and dependency lookups
together. The same holds for a return from a branch that added or removed
files, as [the branch check](tests/kmp_branch_return.py) verifies. Changes to
related `expect` and `actual` declarations still compile the whole target.
An active custom compiler plugin, a source processor, a custom build step or
additional files written by Compose can prevent reuse. A plugin configured only for tests stays out of the
production invocation. See [the shared memory budget](DESIGN.md) and
[the archive comparison](tests/kmp_incremental.py).

## Native compiler reuse

The project server keeps a Kotlin/Native compiler JVM warm for KLIB
builds on stock 2.4.21 and 2.5.0 distributions. Each changed KLIB still
compiles as a whole. The server discards a failed compiler. Run `tandoor stop`
to shut down the worker. Framework links, native test binaries, custom
compiler plugins, `--once` and CI builds use the standalone launcher.

Set `TANDOOR_KONAN_WORKER=off` to disable reuse. With a custom
`TANDOOR_KONAN_HOME`, use `TANDOOR_KONAN_WORKER=on` to request reuse on a
compatible distribution. Launcher overrides such as `JAVA_OPTS` or
`JAVACMD` continue to select the standalone compiler. The
[worker fixture](tests/konan_worker.py) compares warm edits against a
clean standalone compile and checks error recovery and shutdown.

## Compose Multiplatform resources

The default resource directory is `src/commonMain/composeResources` for
a KMP library and `src/main/composeResources` for a JVM library. Add the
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

To relocate shared KMP resources, move the whole directory and add
`sourceDirectory "art/shared"` inside `composeResources`. This selects
`art/shared` relative to the module for every target. Remove all
`src/<sourceSet>/composeResources` directories, including empty ones.
Use one existing static tree with forward slashes and no symlinks,
parent references or generated build outputs. Changing this path requires
a fresh Gradle comparison for imported projects.

The package is required. The resource class defaults to `Res` with
internal visibility. Tandoor generates Kotlin accessors and collectors for
drawables, fonts, strings, arrays and plurals. Put raw files under
`files/`. Language, region, light/dark and density qualifiers select
alternatives. Unsupported names and duplicate variants fail the build.

The JAR includes `composeResources/<package>/`. The AAR and consuming
Android app use `assets/composeResources/<package>/`. Native builds report
a `composeResources` directory alongside the KLIB or framework. Copy its
contents into the app bundle. This directory includes project dependencies.
Tandoor resolves external KLIBs from the target's Kotlin API and runtime
variants. It does not collect separate resource archives from external native
libraries or modify Xcode projects. Keep Gradle staging for an app that needs
those archives.

Android targets with Android resources enabled can also import the
[AboutLibraries 15.3.0 index](DESIGN.md#aboutlibraries-resources). Tandoor
regenerates it under `res/raw` in the AAR, separately from any license list
checked into `commonMain/composeResources`.

Tandoor copies raw files, drawables and fonts in 64 KiB chunks. To check
peak memory on macOS, run this from the repository root with 256 MiB of
temporary space available. The test writes and verifies a 128 MiB file
one block at a time. Without the environment variable it uses 192 KiB.

```sh
TANDOOR_COMPOSE_STRESS=1 cargo test --manifest-path engine/Cargo.toml --locked -j 2 -p tandoor --bin tandoor \
  --config 'target."cfg(unix)".runner="/usr/bin/time -l"' \
  compose_resources::tests::raw_asset_streaming -- --exact
```

On Apple silicon the test binary used 10,436,608 bytes of peak resident
memory. The runner excludes compilation. In a separate debug harness
calling just the generator with the same asset, peak RSS fell from
136,167,424 to 1,966,080 bytes across three runs per version. All six
copies matched the input. Application packaging has separate memory costs.

The KMP Android target defaults to generating an Android R class for
compatibility with existing Tandoor builds. Set `androidResources false`
inside `android {}` for libraries with no Android resources or R class.
An import reads the Android plugin setting. Supplying Android res files
with the switch off fails the build.

Gradle can name the Kotlin module of each target differently, for example
`demo:core` for Android. Kotlin puts that name into internal member names and
metadata, so the import writes `moduleName` into `android {}` or `jvm {}` when
it is not the last part of the module's path, and reports a difference.
Models imported by older versions lack it: import again.

Native builds apply the locked Metro compiler plugin and its options
before Compose and serialization. Metro runs in a standalone compiler.
The KLIB records the short module name and KDoc used in Objective-C headers.

## Gradle migration and limits

Run `tandoor import` in a working Gradle project. Tandoor reads Kotlin Multiplatform
targets, named source sets, dependencies and Apple framework settings. It
compares resolved JVM and Android compile and runtime classpaths and native
KLIBs. Both Android library plugins are recognized. The live fixture uses
`com.android.kotlin.multiplatform.library` with Gradle 9.9.4 and AGP 9.3.3. The hierarchy fixture also checks AGP 9.3.2.
Use `tandoor check --gradle` to repeat the comparison.

The comparison includes the Kotlin compiler arguments, opt-ins, progressive mode,
language and API version, JVM default mode and `allWarningsAsErrors` of each
target's main, host test and device test compilation. A `kotlin` block applies to the
whole module, so import writes what all compared compilations share. What only
some of them have, such as an argument of one target, is reported as a difference.
Arguments that Metro and Compose Hot Reload add by themselves are not. Hot
Reload's generated function key annotations are left out, with a note. A model
saved by an older engine only has the module-wide options, and only
those missing from the build files are reported.

Compose resource
import checks the 1.13.0 plugin, standard generation tasks, explicit
package, visibility and resource class name. For a custom `commonMain`
directory, both the conversion and copy tasks must use the same static
input. Custom task wiring and hot reload still block import.

Custom target names, JS, Wasm, project
cinterop tasks, CocoaPods and per-platform or generated Compose resources are outside
this build path. Import reports unsupported targets and integrations.
Native KSP, device or simulator test execution, XCFramework assembly and
publishing multiplatform metadata are outside the current scope.

Run `python3 -u engine/tests/kmp.py` on an Apple silicon Mac with JDK 21,
Android SDK 36, Kotlin/Native 2.4.21, Xcode, Gradle 9.9.4 and a release
build of Tandoor. Set `GRADLE` and `TANDOOR` to override the executable paths.

For a real-project comparison of a JVM JAR, Android AAR and iOS Simulator
KLIB, see [KotlinConf shared library](KOTLINCONF.md).
