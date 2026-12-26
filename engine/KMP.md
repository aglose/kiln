# Kotlin Multiplatform libraries

A `kmpLibrary` shares Kotlin sources across Android, JVM and Kotlin/Native
compilations. Declare the platforms you ship. Kiln builds the target selected
by a consumer or by `--target`.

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
kiln build :shared --target macosArm64 --steps
kiln build :shared --target iosSimulatorArm64 --framework
kiln test :shared --target android
kiln test :shared --target jvm
kiln test :shared --target macosArm64 --json
kiln build :shared --target macosArm64 --locked --offline
```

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
links automatically. `--framework` without a block requests a dynamic
framework called `Shared`. Set `isStatic true` for an archive of Mach-O
objects. A native compile can be reused when the sources, compiler,
arguments, dependency bytes and previous output still match. Tests execute
again even when their executable is reused.

## Gradle migration and limits

Run `kiln import` in a working Gradle project. Kiln reads Kotlin Multiplatform
targets, named source sets, dependencies and Apple framework settings. It
compares resolved JVM and Android compile and runtime classpaths and native
KLIBs. Both Android library plugins are recognized. The live fixture uses
`com.android.kotlin.multiplatform.library` with Gradle 9.9.4 and AGP 9.3.2.
Use `kiln check --gradle` to repeat the comparison.

The source hierarchy is fixed. Custom target names, JS, Wasm, project
cinterop tasks, CocoaPods and Compose Multiplatform resources are outside
this build path. Import reports unsupported targets and integrations.
Native KSP, device or simulator test execution, XCFramework assembly and
publishing multiplatform metadata are outside the current scope.

Run `python3 -u engine/tests/kmp.py` on an Apple silicon Mac with JDK 21,
Android SDK 36, Kotlin/Native 2.4.21, Xcode, Gradle 9.9.4 and a release
build of Kiln. Set `GRADLE` and `KILN` to override the executable paths.
