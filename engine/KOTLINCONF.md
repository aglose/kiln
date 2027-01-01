# KotlinConf migration and benchmarks

[Compare JVM edits across four tools](#jvm-library-comparison-across-four-build-systems),
[build the five-module application](#build-the-application-with-tandoor) or
[compare its products with Gradle](#compare-the-application-with-gradle).
The measurements immediately below cover only the core library.

## Core library benchmark

[The runner](tests/kotlinconf_core.py) compares the local editing loop for
[`:core` in JetBrains/kotlinconf-app](https://github.com/JetBrains/kotlinconf-app/tree/2e543d696f2916d1de652fd6df1772d370f7c65d/core).
This is a library benchmark. It excludes the UI, application packaging,
JS, Wasm, physical iOS devices and Apple framework linking.

## Run on Apple silicon

Use a release build of Tandoor, JDK 21, Android SDK platform 37.2, Xcode,
Kotlin/Native 2.5.0 and Python 3.9 or newer. Set `JAVA_HOME` and
`ANDROID_HOME`. Check that `~/.konan/kotlin-native-prebuilt-macos-aarch64-2.5.0`
contains the compiler or set `TANDOOR_KONAN_HOME`. Keep other builds idle.

```sh
git clone https://github.com/JetBrains/kotlinconf-app.git /tmp/kotlinconf-app
cargo build --release --locked --manifest-path engine/Cargo.toml -p tandoor
python3 -u engine/tests/kotlinconf_core.py /tmp/kotlinconf-app \
  --tandoor engine/target/release/tandoor --rounds 5 --out /tmp/kotlinconf-core.json
```

The script reads the pinned Git commit using `git archive`. Both projects
are disposable. Local changes in the clone stay untouched. The Gradle side
uses its original project, plugins and 9.9.1 wrapper. Tandoor gets a hand-written
[KMP library](KMP.md) declaration and the same four Kotlin source files. Both
select Kotlin 2.5.0, AGP 9.3.3, JVM 21, Android bytecode 11, Android SDK 37.2 and
minSdk 28. Their build graphs and compiler flags can still differ.

The initial untimed setup can fetch dependencies. Pass `--offline` to require
cached setup dependencies as well. Provision the Gradle wrapper distribution
and Kotlin/Native dependencies beforehand for an offline host. Each tool
runs an untimed offline warm-up before its rounds. Timed invocations use
`--offline` with the Gradle build cache and Tandoor shared action cache disabled.
Gradle's configuration cache, local incremental outputs and warm workers
remain enabled. By default Tandoor runs first. Add `--gradle-first` to reverse the order.
The runner stops its own Tandoor server and leaves existing Gradle daemons alone.
It records the one-minute system load at the start of each timed command.
The [manual macOS job](../.github/workflows/engine-kmp-profile.yml) saves
the raw measurements as an artifact.

## Work and checks

Each invocation produces a JVM JAR, Android AAR and iOS Simulator arm64
KLIB. Tandoor's `--klib` suppresses linking even though a framework is
declared. Gradle runs `:core:jvmJar`, `:core:bundleAndroidMainAar` and
`:core:compileKotlinIosSimulatorArm64`. The harness rejects a framework
in Tandoor's target directory.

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
commands, load readings, output hashes and Tandoor binary digest.

| Run order | Tool | Unchanged | Edit | Undo |
|---|---|---:|---:|---:|
| [Tandoor first](benchmarks/kotlinconf-core/tandoor-first.json) | Tandoor | 58 | 470 | 385 |
| Tandoor first | Gradle | 546 | 765 | 801 |
| [Gradle first](benchmarks/kotlinconf-core/gradle-first.json) | Tandoor | 57 | 472 | 521 |
| Gradle first | Gradle | 537 | 735 | 749 |
| Both orders, 10 samples per cell | Tandoor | 57 | 471 | 468 |
| Both orders, 10 samples per cell | Gradle | 540 | 746 | 760 |

The median edit took 275 ms less with Tandoor. All three products reflected
each edit and returned to their original payload hashes on undo. Other
work was running on this Mac. The one-minute load ranged from 5.87 to
6.20, and the Tandoor undo median varied by 136 ms across runs. Treat these
as observations for this library on this machine. Whole-app and cold
builds need separate measurements.

## JVM library comparison across four build systems

The [four-way runner](tests/kotlinconf_jvm.py) races Tandoor, Gradle,
Bazel and Buck2 on two JVM projects:

- `core` is KotlinConf's `:core` library from the same pinned commit, with
  one small function and one module that uses it. Gradle and Tandoor build
  it as the multiplatform library that it is.
- `modules` is [generated](tests/kotlinconf_fourway/fixture.py): 30 modules
  in five layers with 360 Kotlin files, coroutines and serialization. The
  same bytes come out every time.

On 1 January 2027 each tool ran eight rounds on an M4 Pro with four
threads. The tables give the median wall time in milliseconds, with the
fastest in bold. The last column is Tandoor's own range. **Tandoor was the
fastest in 12 of 13 jobs on `modules` and in 7 of 12 on `core`.**

`modules` ([416 measurements](benchmarks/kotlinconf/jvm-fourway-modules.json)):

| Job | Tandoor | Gradle | Bazel | Buck2 | Tandoor's range |
|---|---:|---:|---:|---:|---:|
| Clean, cold | **8,560** | 14,754 | 13,608 | 20,969 | 8,259–12,973 |
| Clean, warm | **6,178** | 9,050 | 8,340 | 15,095 | 5,812–8,330 |
| Restart | **69** | 2,733 | 3,172 | 2,920 | 54–76 |
| Cold edit | **1,926** | 4,877 | 5,362 | 5,562 | 1,831–2,042 |
| Unchanged | **30** | 460 | 109 | 47 | 20–165 |
| Body edit | **108** | 525 | 369 | 221 | 91–200 |
| Undo | **115** | 570 | 372 | 226 | 82–133 |
| Low body edit | **133** | 641 | 444 | 312 | 107–175 |
| Signature | **189** | 646 | 390 | 270 | 162–251 |
| Low signature | **1,805** | 2,256 | 3,076 | 4,897 | 1,548–1,893 |
| New file | **83** | 558 | 399 | 256 | 67–108 |
| Branch return | **264** | 877 | 1,088 | 561 | 227–408 |
| Test | 690 | 988 | **628** | 1,053 | 675–717 |

`core` ([384 measurements](benchmarks/kotlinconf/jvm-fourway-core.json)):

| Job | Tandoor | Gradle | Bazel | Buck2 | Tandoor's range |
|---|---:|---:|---:|---:|---:|
| Clean, cold | **3,412** | 12,733 | 9,449 | 14,895 | 2,882–5,738 |
| Clean, warm | **1,032** | 2,866 | 2,734 | 5,734 | 914–2,145 |
| Restart | **35** | 3,323 | 3,812 | 756 | 32–59 |
| Cold edit | **3,258** | 7,223 | 5,781 | 4,821 | 2,759–3,938 |
| Unchanged | **18** | 437 | 90 | 27 | 9–25 |
| Body edit | **159** | 837 | 455 | 223 | 137–172 |
| Undo | **39** | 839 | 444 | 228 | 24–52 |
| Signature | 558 | 879 | 435 | **202** | 519–594 |
| Low signature | 719 | 961 | **525** | 562 | 680–807 |
| New file | 415 | 834 | 431 | **192** | 370–570 |
| Branch return | 442 | 864 | 445 | **205** | 343–501 |
| Test | 3,658 | 1,189 | **808** | 1,019 | 3,538–3,747 |

Other work was running on this Mac. The one-minute load ranged from 3 to
23 in the first race and from 5 to 32 in the second. The clean builds have
the widest ranges. An earlier run of the jobs on `core` with a server had
the same five losses.

**The jobs.** "Clean" builds a fresh folder with a server that has just
started (cold) or has already built an unrelated module (warm). "Restart"
stops the server and builds without a change. The cost of starting a
server is its time less that of "unchanged". "Cold edit" changes a
function body after a stop. "Signature" changes a function that only its
own module calls in `modules`, and builds the library alone in `core`.
"Low signature" changes a function with callers in other modules, which
have to be compiled again: 23 of them in `modules`, one in `core`. "Branch
return" comes back from a branch that changed files and a signature, after
building that branch. "Test" runs one JUnit test after an edit to the code
that it checks.

**Where Tandoor loses.**

- *Test, both projects.* The process of the tests ends about 0.4 s late.
  A daemon thread waits for Tandoor in a read of standard input, and Java
  waits for such a thread when it exits. An empty program took 29 ms, and
  496 ms with one thread in such a read.
- *Test, `core`.* `tandoor build` uses the variant `main` for a library,
  and `tandoor test` uses `debug` as soon as the project has an Android
  target. The server keeps one variant, so each change between the two
  ends the compiler's JVM and compiles `:core` in a new one, for 2.8 s. A
  second test in a row takes 0.7 s.
- *Signature, low signature, new file and branch return, `core`.* Tandoor
  compiles a multiplatform module as a whole unless only the value of a
  string changed. In the ordinary modules of the other project the same
  jobs are incremental, and Tandoor leads.
  Since this race, a return to a branch takes the earlier classes from
  the server, also if the branches have different files. In a later race
  of eight rounds its median was 28 ms, with 232 ms for Buck2, 510 ms for
  Bazel and 262 ms for Tandoor before the change.
- *Branch return, `core`.* Tandoor compiles the multiplatform module as a
  whole again when it comes back from a branch.
- *Signature, low signature and new file, `core`.* In this race Tandoor
  compiled the whole module for these. It now [compiles only the files
  that matter](KMP.md#changed-and-new-declarations). A later race of eight
  rounds against Bazel and Buck2
  ([all timings](benchmarks/kotlinconf/jvm-declaration-edits-core.json))
  gave these medians in milliseconds:

  | Job | Tandoor | Bazel | Buck2 | Tandoor's range |
  |---|---:|---:|---:|---:|
  | Signature | **217** | 450 | 293 | 192–347 |
  | Low signature | **416** | 527 | 1,072 | 388–541 |
  | New file | **121** | 477 | 278 | 98–199 |

  The one-minute load ranged from 5 to 29, and Buck2 was slower than in
  the table above. Its best signature round took 195 ms, so that lead is
  small.

**Equal work.** After every build the runner looks for the new text in the
class files and compares the classes of all tools: 3,500 in `modules` and
79 in `core`, byte for byte, in every job and round. Five value classes in
`core` are compared only between Gradle and Tandoor and between Bazel and
Buck2. Their code is the same, but Kotlin writes other metadata for
multiplatform sources, which the rules of Bazel and Buck2 cannot declare.
ZIP timestamps, manifests and module metadata outside of class files are
not compared.

**Configuration.** All tools use Kotlin 2.5.0, JDK 21 and the same
libraries. Bazel and Buck2 get the [JARs of Tandoor's
lock](tests/kotlinconf_fourway/inputs.py). Downloads happen before the
race. Shared caches are off and local outputs stay.

| Tool | Setup |
|---|---|
| [Gradle 9.9.1](tests/kotlinconf_fourway/native.py) | Configuration cache, parallel, daemon. `--no-watch-fs`, because with file watching Gradle called changed files up to date on this Mac. Without it "unchanged" was no slower. |
| [Bazel 9.4.0](tests/kotlinconf_fourway/bazel.py) | The official `rules_kotlin` 2.5.0 with its persistent worker, ABI JARs, reduced class paths and pruned dependencies. No sandbox. |
| [Buck2 2026-12-25](tests/kotlinconf_fourway/buck.py) | The Kotlin rules of its bundled prelude with its persistent worker and incremental compilation. Workers live across commands, and the state of materialized files, dependency files and incremental actions is kept on disk. |

The prelude has no checksums for Kotlin 2.5.0, so the runner adds that one
row. On Apple silicon it also adds a second local platform, which lets the
prelude run its x86-64 `protoc`. Buck2 compiles its Kotlin worker in every
new project, which takes minutes. Its clean builds therefore start from a
copy of a project that has one. Two of its settings,
`sqlite_dep_file_state` and `sqlite_incremental_state`, are in the program
but not in its documentation. Without them it compiled everything again
after a restart.

Bazel and Buck2 are asked for every module that the application needs.
Asked only for the application, they skip the classes of the lower modules
and build just their interfaces, while Gradle and Tandoor always make
both. A separate check of the two low edits, six builds each on a busy
machine, found no clear gain from the shorter request.

**How to reproduce.** Install Bazelisk and Buck2, set `JAVA_HOME` to JDK 21
and, for Gradle's build of `:core`, `ANDROID_HOME`.

```sh
python3 -u engine/tests/kotlinconf_jvm.py /tmp/kotlinconf-app --fixture modules \
  --tandoor engine/target/release/tandoor --rounds 8 --out /tmp/jvm-modules.json
```

The [workflow](../.github/workflows/engine-jvm-fourway.yml) runs both
projects on Linux x86-64 when started by hand. It has not run yet, so
there are no Linux results. It uses Buck2 2027-01-01, because the release
of 2026-12-25 can no longer be downloaded.

### The first race

On 26 December 2026 an earlier version of the runner measured three jobs
on `:core` with two threads and small custom rules for Bazel and Buck2.
All 78 class files were equal. The medians of [eight rounds](benchmarks/kotlinconf/jvm-fourway.json) in
milliseconds:

| Tool | Unchanged | Time zone edit | Undo | Edit range |
|---|---:|---:|---:|---:|
| Tandoor | 10 | 406 | 379 | 366–796 |
| Bazel 9.4.0 | 83 | 537 | 481 | 446–667 |
| Buck2 2026-12-25 | 126 | 638 | 543 | 519–734 |
| Gradle 9.9.1 | 601 | 777 | 743 | 692–910 |

## Build the application with Tandoor

The [migration script](tests/kotlinconf_migrate.py) takes the same pinned
Git revision and writes a new project outside the clone. It uses handwritten
XDL for `:core`, `:app:ui-components`, `:app:shared`, `:app:desktopApp` and
`:app:androidApp`. It keeps the version catalog and two Native runtime
settings. The new directory has no Gradle build scripts or wrapper. You can
create and build it without running Gradle.

Use the tools and clone above, plus Android build tools 36.0.0. Choose a
new destination with an existing parent directory.

```sh
export PATH="$PWD/engine/target/release:$PATH"
python3 -u engine/tests/kotlinconf_migrate.py /tmp/kotlinconf-app /tmp/kotlinconf-tandoor
(
  set -e
  cd /tmp/kotlinconf-tandoor
  tandoor lock
  tandoor build :app:androidApp --locked
  tandoor build :app:desktopApp --locked
  tandoor test :app:shared --target jvm --locked
  tandoor build :app:shared --target iosSimulatorArm64 --klib --locked
  tandoor build :app:shared --target iosSimulatorArm64 --framework --variant debug --locked
)
```

Tandoor generates the Compose accessors and processed resources from source.
The [AboutLibraries model](tests/kotlinconf_about.py) checks the pinned
build inputs before deriving the Android resource. The plugin looks for
the variant prefix `androidMain`, while the classpath names start with
`androidCompile` and `androidRuntime`. No classpath qualifies, so the
index contains zero libraries. CI checks the real Gradle task inputs.
The full license list is a separate checked-in Compose asset. Migration
stops on unreviewed configuration or a need for dependency collection.

## Compare the application with Gradle

Use a separate clean reference clone at the pinned revision. These Gradle
tasks write build outputs there. Each comparison creates its own temporary
Tandoor project. The [manual macOS job](../.github/workflows/engine-kmp-profile.yml)
also runs the standalone migration and saves JSON reports.

```sh
export TANDOOR="$PWD/engine/target/release/tandoor"
ref=/tmp/kotlinconf-app
git -C "$ref" checkout --detach 2e543d696f2916d1de652fd6df1772d370f7c65d
(
  cd "$ref" && ./gradlew :app:ui-components:jvmJar :app:shared:jvmJar :app:shared:jvmTest \
    :app:shared:linkDebugFrameworkIosSimulatorArm64 :app:androidApp:assembleDebug \
    :app:desktopApp:jar --no-build-cache --max-workers=3
)
python3 -u engine/tests/kotlinconf_ui.py "$ref" --out /tmp/ui.json
python3 -u engine/tests/kotlinconf_shared.py "$ref" --framework --out /tmp/shared.json
python3 -u engine/tests/kotlinconf_tests.py "$ref"
python3 -u engine/tests/kotlinconf_desktop.py "$ref" --out /tmp/desktop.json
python3 -u engine/tests/kotlinconf_android.py "$ref" --out /tmp/android.json
python3 -u engine/tests/kotlinconf_profile.py "$ref" --rounds 4 --out /tmp/profile.json
```

The [APK timing runner](tests/kotlinconf_profile.py) uses the dependencies
cached by those comparisons. Each round alternates which tool goes first.
It times unchanged builds, a shared Kotlin edit, a shared asset edit and
each undo offline. It checks the string in DEX and the asset inside the APK
after each build. Tandoor must restore its original signed APK checksum.
The [40 local measurements](benchmarks/kotlinconf/android-profile.json)
used the release binary built for the resource migration, JBR 21, two
Tandoor threads and a two-worker Gradle limit. The following medians are
milliseconds across four alternating rounds on 26 December 2026.

| Warm Android debug APK | Tandoor | Gradle |
|---|---:|---:|
| Unchanged | 51 | 749 |
| Shared Kotlin edit | 3,626 | 2,691 |
| Undo Kotlin edit | 2,912 | 1,934 |
| Shared asset edit | 151 | 836 |
| Undo asset edit | 145 | 746 |

This Mac had background activity, with one-minute load from 6.10 to
6.96 on 12 cores. Each cell has four observations. These numbers describe
this particular machine and workload. A separate Tandoor trace of a second
shared string edit spent 3.095 seconds compiling the shared module,
0.146 seconds on D8 and 0.076 seconds packaging. The Kotlin compiler
currently processes the entire KMP module after a source change.

### Server memory and undo

The [offline profile](tests/kotlinconf_memory.py) builds the five-module
migration with two Tandoor threads, a warm dependency store and no action
cache. Each run starts a new server with empty project outputs. It checks
the signed APK and the DEX string after every edit, undoes each change
and reproduces the final edit from scratch on a second server. The
[Android CI job](../.github/workflows/engine-kotlinconf.yml) adds
`--clean-all` to repeat **every** edit from scratch. CI also verifies
that the unchanged build leaves the saved state file untouched and that
each undo restores the shared Kotlin outputs. In addition to the signed
APK, the job compares shared class files and normalized Kotlin lookup
records on unchanged builds, undos and clean rebuilds. Reusing an old
compilation for a fresh edit fails this check.

The job summary shows the total edit time, shared Kotlin and DEX steps,
APK packaging time and peak server tree RSS for each new edit. The median
excludes warmup, undo and clean builds. The downloadable JSON also records
those builds. CI enforces output equality without a timing threshold.

After the Android comparison has populated the store, put the release
binary to measure first on `PATH`. Use the same debug signing key and
the same JDK for both runs.

```sh
PATH="$before/bin:$PATH" python3 -u engine/tests/kotlinconf_memory.py "$ref" --out /tmp/before.json
PATH="$after/bin:$PATH" python3 -u engine/tests/kotlinconf_memory.py "$ref" \
  --baseline /tmp/before.json --check-reuse --out /tmp/after.json
```

These four runs used JBR 21.0.6 on the same 12-core Mac on 26 December
2026. The original binary was built from `3b9d622`. Times are milliseconds.
Initial and unchanged each have one sample per run. Edit and undo show
the medians of four changes to `MapHandler.kt` and four reversions.
Peak RSS sums the server and its children every 250 ms. Shared pages
can count twice and short spikes can be missed.

| Run in order | Host load | Initial | Unchanged | New edit | Undo | Peak MiB |
|---|---:|---:|---:|---:|---:|---:|
| [Original](benchmarks/kotlinconf/android-memory-before.json) | 4.6–6.3 | 20,945 | 52 | 3,563.5 | 2,867.0 | 2,680.5 |
| [Updated under load](benchmarks/kotlinconf/android-memory-after.json) | 33.1–36.9 | 36,320 | 86 | 4,951.5 | 375.5 | 2,191.3 |
| [Original repeat](benchmarks/kotlinconf/android-memory-before-repeat.json) | 15.7–26.6 | 22,461 | 64 | 3,078.0 | 2,891.0 | 2,718.6 |
| [Updated repeat](benchmarks/kotlinconf/android-memory-after-repeat.json) | 10.9–14.2 | 17,652 | 51 | 3,083.5 | 272.0 | 2,438.7 |

All 11 signed APK hashes matched across runs. Both updated runs restored
the shared classes on all four undos. New shared edits still compile the
whole target. Other builds were running on the Mac, especially during
the first updated run. Host load is the range of one-minute averages at
build start. Memory pressure and varying CPU availability limit what these
runs can establish about peak memory or speed on a new edit.

### Compare fresh Kotlin edits

The [paired runner](tests/kotlinconf_edits.py) starts two servers in
different output directories and alternates which binary goes first.
Each change replaces a message in shared Kotlin with a fresh string.
The runner checks the string in DEX, the shared asset, all shared class
files, Kotlin lookup records and the entire signed APK after each pair.
Only the root path of generated lookup sources is normalized. A history
hit fails the comparison. After both servers stop, a clean offline build
of the final revision checks the same APK, classes and lookup records.
Use a warm dependency store and the same signing key. Allow enough RAM
for both workers. Use `--threads N` to change the two-thread budget for both
binaries together.

```sh
python3 -u engine/tests/kotlinconf_edits.py "$ref" "$before/bin/tandoor" "$after/bin/tandoor" \
  --rounds 8 --out /tmp/edits.json
```

**Historical experiment.** The measured update enabled two Kotlin backend
threads. Tandoor removed that override after [a separate Compose test](KMP.md#jvm-and-android-edits)
found missing methods in successful compilations. These timings apply only
to the binaries measured here.

The [paired Android results](benchmarks/kotlinconf/android-shared-edits.json)
compare `21b4348` with `e896e8f` on an M4 Pro with JBR 21.0.6, two Tandoor
threads and the default worker heap. These are eight new edits per binary
on 26 December 2026. The first build and final clean check are excluded.

| Metric | Baseline | Updated |
|---|---:|---:|
| Median edit to signed debug APK | 2,435 ms | 2,211 ms |
| Median shared Kotlin step | 2,254 ms | 2,025 ms |
| Highest sampled server tree RSS during edits | 2,635.9 MiB | 2,749.3 MiB |

The updated build finished first in all eight pairs. Median wall time
fell 9.2% and the largest RSS sample rose 113.4 MiB. The machine was
shared with other workloads. The one-minute load average ranged from
5.4 to 6.1 at edit start. RSS sampling can miss short peaks or count
shared pages more than once.

This mixed Compose library still needs full Kotlin compilation. The
updated build uses two JVM code generation threads and reuses class
descriptions for unchanged output bytes. The comparison measures those
changes together. All nine pairs including the initial build matched
on signed APK bytes, shared classes and normalized lookups. The final
clean build matched all three as well.

### Reusing shared files across edits

Tandoor now records the common roots during source discovery. On the migrated
`:app:shared` module, collecting 118 source paths and building the common
source argument took 503–646 µs per pass, down from 724–1,043 µs.
This isolated Rust measurement ran four batches of 100 passes in
baseline, updated, updated, baseline order. The ordered paths and all
12,293 bytes of the compiler argument matched.

Undo history now shares unchanged file buffers between consecutive
results. A separate Rust allocator probe replayed eight revisions of
the same KotlinConf output tree, including 790 classes, module metadata
and lookup records. Each revision changed one digit of the marker in
`MapHandlerKt.class`. Live allocations retained after saving all eight
results fell from 35,183,680 to 5,171,989 bytes (85.3%). This measures
the history in isolation. The compiler JVM dominates server memory.

The [paired app run](benchmarks/kotlinconf/android-shared-reuse.json)
compared `6e6b86e` with `0f83886` on the same M4 Pro with JBR 21.0.6,
two Tandoor threads and the default heap. Both binaries used the now-removed
two-thread Kotlin backend. These timings predate the correctness fix. Each row summarizes eight fresh edits
per binary, excluding initial and clean builds.

| Metric | Baseline | Updated |
|---|---:|---:|
| Median edit to signed debug APK | 2,664.5 ms | 2,598.0 ms |
| Median shared Kotlin step | 2,456.5 ms | 2,341.1 ms |
| Median shared DEX step | 131.2 ms | 126.5 ms |
| Median APK packaging step | 65.7 ms | 73.5 ms |
| Highest sampled server tree RSS during edits | 2,480.9 MiB | 2,737.8 MiB |

The updated build finished first in six pairs. Its median was 2.5% lower,
but its slowest loss was 557 ms and peak sampled RSS rose 257 MiB.
One-minute load averages ranged from 7.0 to 8.2. This run does not
establish a consistent end-to-end speedup or a reduction in process
memory. All pairs and the final clean rebuild matched on APK bytes,
shared classes and normalized lookups.

### Local application checks on 26 December 2026

These reports came from successive development builds on Apple silicon.
They describe the pinned Android debug and desktop artifacts and the
shared libraries. The core timings above used an earlier binary.

- [UI](benchmarks/kotlinconf/ui.json) matched 118 resources, 176 collector
  entries and all 139 class names on each JVM and Android target. See
  [the UI checks](KOTLINCONF_UI.md) for the translation edit and KLIB ABI.
- [Shared](benchmarks/kotlinconf/shared.json) matched all 775 JVM and 790
  Android class names. All except the 13 generated resource classes on
  each target matched byte for byte. The generated public APIs matched.
  The same ten JVM tests passed. The simulator KLIB ABI and all 272
  staged resources matched. The [static arm64 debug framework](benchmarks/kotlinconf/framework.json) matched
  Gradle's module map, 24,301-line Objective-C header and 30,819 exported
  symbols, including 1,096 Objective-C symbols.
- [Desktop](benchmarks/kotlinconf/desktop.json) matched JAR entry names,
  public signatures, application bytecode and resources. Eight generated
  resource classes differed internally. A title edit matched a clean
  build. Undo restored the original Tandoor JAR.
- [Android](benchmarks/kotlinconf/android.json) matched all 2,278 KotlinConf
  class names, decoded manifest and resource table, and 838 non-DEX
  entries including compression, 272 Compose assets and eight native
  libraries. The comparison ignores source line numbers in binary XML.
  The unchanged build ran zero of 506 steps. A shared asset edit ran only
  packaging and matched a clean signed APK. Undo restored its original hash.

Gradle produced 29,090 classes in 17 DEX files and a 51,486,724-byte APK.
Tandoor produced 29,205 in 186 files and a 53,857,520-byte APK. The inventory
differences were D8-generated helpers, seven unique to Gradle and 122 to
Tandoor.

### Fresh edits in a mixed Compose file

The [signed APK measurements](benchmarks/kotlinconf/mixed-edits.json)
compare `7597560` with sibling verification. Each fresh session built the
five-module migration at revision `2e543d6`, changed the preview title in
`MainHeader.kt` from `Schedule` to `Agenda00` to warm up, then changed it
to `Agenda01` through `Agenda08`. The file also declares an enum. The
final edit started from the original source and inserted an optional
`titleSuffix: String = ""` parameter before `endContent`.

| Median CLI wall time | Before | After | Runs per binary |
|---|---:|---:|---:|
| Signed debug APK from empty outputs | 33.03 s | 24.41 s | 2 |
| Fresh preview title edit to signed APK | 3.713 s | 0.532 s | 16 |
| Public signature edit to signed APK | 13.85 s | 9.68 s | 2 |

All 16 measured title edits compiled one file with sibling verification.
The previous binary compiled the module for all 16. The signature edit
compiled both UI components and the shared caller in both builds.
Matching revisions had identical signed APKs, Kotlin class tree hashes
and snapshot hashes across the four sessions. The final title edit also
matched a separate empty-output build with the original binary.

The runs alternated order across two pairs on a shared M4 Pro with JBR 21,
one Tandoor thread, two JVM processors, a 2560 MiB heap and the action cache
disabled. Disk pressure interrupted an additional session after its clean
build. The raw data retains that result outside the pairs. Host load
varied, especially during the baseline sessions. The 85.7% reduction is
specific to the repeated title edit. The clean and signature changes
have too few samples to attribute their timing differences to this path.

### Android 16 launch check

Both signed debug APKs passed on a fresh headless Pixel 6 AVD on Apple
silicon. The [Android CI job](../.github/workflows/engine-kotlinconf.yml)
runs this on Linux x86_64. The [driver](tests/kotlinconf_launch.py) verifies
both signatures and identities, installs one APK at a time, requests DEX
verification and checks the resumed activity and Compose controls.
Each fresh install displayed the privacy notice and reached notification
setup after **Reject**. The driver removes each installation and refuses
to replace existing app data. Use a disposable English API 36 AVD named
`tandoor`. With the reference APK built as above, export the verified APK to a new file first.

```sh
python3 -u engine/tests/kotlinconf_android.py "$ref" --export-apk /tmp/kotlinconf-debug.apk
python3 -u engine/tests/kotlinconf_launch.py \
  "$ref/app/androidApp/build/outputs/apk/debug/androidApp-debug.apk" \
  /tmp/kotlinconf-debug.apk --device emulator-5554
```

This covers initial onboarding only. Desktop launch, a complete iOS app,
release signing, JS and Wasm remain unverified. The server and admin tools
are outside the migration.

### Separate D8 compatibility experiment

KotlinConf pins AGP 9.3.3. Its D8 9.3.28 supports Kotlin metadata through
2.4.0 and warns when rewriting the app's Kotlin 2.5.0 metadata. Both
timed builds keep the upstream tools. To try only the newer Android
builder in another new directory, use the explicit override and relock.

```sh
python3 -u engine/tests/kotlinconf_migrate.py "$ref" /tmp/kotlinconf-builder --android-builder 9.5.3
(
  cd /tmp/kotlinconf-builder && tandoor lock :app:androidApp --variant debug &&
  tandoor build :app:androidApp --locked --variant debug --json
)
```

The opt-in build used D8 9.5.29 and produced no warnings. It passed the
same structural checks with 186 DEX files. The signed APK was 53,848,068
bytes. Only the original pinned APKs were tested on the emulator.
The smaller [regression fixture](tests/d8_metadata.py) checks the version
diagnostic, explicit override and clean offline APK reproducibility.
