# KotlinConf shared library benchmark

[The runner](tests/kotlinconf_core.py) compares the local editing loop for
[`:core` in JetBrains/kotlinconf-app](https://github.com/JetBrains/kotlinconf-app/tree/2e543d696f2916d1de652fd6df1772d370f7c65d/core).
This is a library benchmark. It excludes the UI, application packaging,
JS, Wasm, physical iOS devices and Apple framework linking.

## Run on Apple silicon

Use a release build of Kiln, JDK 21, Android SDK platform 37.2, Xcode,
Kotlin/Native 2.5.0 and Python 3.9 or newer. Set `JAVA_HOME` and
`ANDROID_HOME`. Check that `~/.konan/kotlin-native-prebuilt-macos-aarch64-2.5.0`
contains the compiler or set `KILN_KONAN_HOME`. Keep other builds idle.

```sh
git clone https://github.com/JetBrains/kotlinconf-app.git /tmp/kotlinconf-app
cargo build --release --locked --manifest-path engine/Cargo.toml -p kiln
python3 -u engine/tests/kotlinconf_core.py /tmp/kotlinconf-app \
  --kiln engine/target/release/kiln --rounds 5 --out /tmp/kotlinconf-core.json
```

The script reads the pinned Git commit using `git archive`. Both projects
are disposable. Local changes in the clone stay untouched. The Gradle side
uses its original project, plugins and 9.9.1 wrapper. Kiln gets a hand-written
[KMP library](KMP.md) declaration and the same four Kotlin source files. Both
select Kotlin 2.5.0, AGP 9.3.3, JVM 21, Android bytecode 11, Android SDK 37.2 and
minSdk 28. Their build graphs and compiler flags can still differ.

The initial untimed setup can fetch dependencies. Pass `--offline` to require
cached setup dependencies as well. Provision the Gradle wrapper distribution
and Kotlin/Native dependencies beforehand for an offline host. Each tool
runs an untimed offline warm-up before its rounds. Timed invocations use
`--offline` with the Gradle build cache and Kiln shared action cache disabled.
Gradle's configuration cache, local incremental outputs and warm workers
remain enabled. By default Kiln runs first. Add `--gradle-first` to reverse the order.
The runner stops its own Kiln server and leaves existing Gradle daemons alone.
It records the one-minute system load at the start of each timed command.
The [manual macOS job](../.github/workflows/engine-kmp-profile.yml) saves
the raw measurements as an artifact.

## Work and checks

Each invocation produces a JVM JAR, Android AAR and iOS Simulator arm64
KLIB. Kiln's `--klib` suppresses linking even though a framework is
declared. Gradle runs `:core:jvmJar`, `:core:bundleAndroidMainAar` and
`:core:compileKotlinIosSimulatorArm64`. The harness rejects a framework
in Kiln's target directory.

Each round builds unchanged sources, changes `EVENT_TIME_ZONE` in
`EventTimeZone.kt` from Berlin to a new city, then restores Berlin and
builds again. A monotonic clock measures elapsed seconds per invocation,
including client startup. Editing, inspection and hashing occur outside the
timer. The JSON includes commands, samples, medians, tool versions and hashes.
It measures warm latency only. It does not measure memory or cold startup.

The runner reads the expected string from the compiled JVM class, Android
`classes.jar` and native IR. It checks all 78 class names and bytecode
versions, the native target and compiler version, and compares the native
signature index across engines. Within each engine, each edit must change all
three payload hashes, and each undo and unchanged build must reproduce the
warm-up hashes. The JVM and Android hashes cover class files, and the KLIB
hash covers unpacked entries. These checks do not imply byte-identical
archives or full behavioral equivalence between the engines.

## Local observations on 26 December 2026

The two runs used the same release binary built from `05a7fb6` on a 12-core Apple M4 Pro with
24 GiB of memory, macOS 26.1 and JDK 21.0.6. Setup was offline. Each row
below gives median wall time in milliseconds. The last two rows pool the
individual samples from both runs. The links include all 60 timings, the
commands, load readings, output hashes and Kiln binary digest.

| Run order | Tool | Unchanged | Edit | Undo |
|---|---|---:|---:|---:|
| [Kiln first](benchmarks/kotlinconf-core/kiln-first.json) | Kiln | 58 | 470 | 385 |
| Kiln first | Gradle | 546 | 765 | 801 |
| [Gradle first](benchmarks/kotlinconf-core/gradle-first.json) | Kiln | 57 | 472 | 521 |
| Gradle first | Gradle | 537 | 735 | 749 |
| Both orders, 10 samples per cell | Kiln | 57 | 471 | 468 |
| Both orders, 10 samples per cell | Gradle | 540 | 746 | 760 |

The median edit took 275 ms less with Kiln. All three products reflected
each edit and returned to their original payload hashes on undo. Other
work was running on this Mac. The one-minute load ranged from 5.87 to
6.20, and the Kiln undo median varied by 136 ms across runs. Treat these
as observations for this library on this machine. Whole-app and cold
builds need separate measurements.

## Remaining work for the application

The next module is `:app:ui-components`. It needs generated Compose resource
accessors and platform resource packaging alongside its
[shared source sets](KMP_HIERARCHY.md). Then `:app:shared` needs Metro,
serialization, test-only power-assert and a static simulator framework.
Check the generated Objective-C header and exported symbols against Gradle.
The library measurements above skip that link entirely.

Before timing the Android and desktop apps, compare APK manifests, resource
tables, Compose assets and dex class inventories, including the generated
AboutLibraries resource. Compare desktop class names and run the same
shared tests. For both apps verify that the edit reaches the product and
that Kiln matches its own clean build after editing and reverting.
