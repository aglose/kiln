# ![Tandoor](docs/assets/tandoor.svg)

<p align="center">
  <a href="#quickstart"><strong>Quickstart</strong></a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#migration">Migration</a> ·
  <a href="#for-agents">For agents</a> ·
  <a href="engine/CI.md">CI</a> ·
  <a href="engine/DESIGN.md">Architecture</a> ·
  <a href="LICENSE">Apache 2.0</a>
</p>

**Tandoor builds Kotlin libraries and Android apps without starting Gradle.** A Rust engine tracks what changed, keeps compilers warm and explains each rebuild. Describe a module in `tandoor.xdl`, lock its dependencies and build a JAR, AAR, APK or app bundle.

Import a [Gradle variant](#from-gradle) or a [Bazel or Buck2 target](#from-bazel-or-buck2) and compare the builds side by side. You can also [speed up Gradle CI without migrating](#keep-gradle).

## Benchmarks

**Try your own Android app.** Run `tandoor benchmark` in a trusted Gradle checkout, or `./tandoor benchmark -p ../my-app` from this repository. It compares committed HEAD in temporary copies and writes an offline report for each job. [Requirements, checks and options](engine/BENCHMARK.md)

**Tandoor rebuilt the KotlinConf `:core` JVM library in 406 ms after an edit.** That was the lowest median among Tandoor, Bazel, Buck2 and Gradle. All four produced identical bytes for each of the 78 class files after every build.

![Median milliseconds for edit, unchanged build and undo. Tandoor 406, 10, 379. Bazel 537, 83, 481. Buck2 638, 126, 543. Gradle 777, 601, 743.](docs/assets/jvm.svg)

Eight warm rounds on one Apple M4 Pro with Kotlin 2.5.0 and JBR 21. Lower is faster. Bazel and Buck2 used custom persistent workers and pre-resolved dependencies. Gradle used the original multiplatform project with configuration caching. Edit ranges overlap.

[Reproduce the comparison](engine/KOTLINCONF.md#jvm-library-comparison-across-four-build-systems) · [View all 96 samples](engine/benchmarks/kotlinconf/jvm-fourway.json)

<details>
<summary>Versions, medians and edit ranges in milliseconds</summary>

| Tool | Edit | Edit range | Unchanged | Undo |
|:--|--:|--:|--:|--:|
| **Tandoor** | **406** | 366–796 | **10** | **379** |
| Bazel 9.4.0 | 537 | 446–667 | 83 | 481 |
| Buck2 2026-12-25 | 638 | 519–734 | 126 | 543 |
| Gradle 9.9.1 | 777 | 692–910 | 601 | 743 |

Measured on December 26, 2026. The raw reports use Tandoor’s former name, `kiln`. The harness checks class names and bytes. Archive metadata, cold starts and Android packaging are outside this benchmark.

</details>

**What changes for a full Android app?** In [four warm rounds building the KotlinConf debug APK](engine/KOTLINCONF.md#compare-the-application-with-gradle), Tandoor finished a shared asset edit in **151 ms** versus Gradle’s **836 ms**. Gradle won the shared Kotlin edit, **2,691 ms** versus **3,626 ms**. Tandoor recompiled the whole shared module. In a large app, DuckDuckGo, [edits are not faster than with Gradle yet](engine/GAPS.md). Measure the edits your team makes most.

## Quickstart

Build the [two-module Compose sample](engine/example) and run its tests. Use macOS or Linux with Rust and Cargo, JDK 17+ (`JAVA_HOME`), Android SDK platform 36 and Build Tools 36.0.0 (`ANDROID_HOME`). The first build downloads dependencies.

```sh
git clone https://github.com/aglose/tandoor.git
cd tandoor
cargo build --release --locked --manifest-path engine/Cargo.toml -p tandoor
export TD="$PWD/engine/target/release/tandoor"

cd engine/example
"$TD" build :app --locked
"$TD" why :app --json
"$TD" test :greeting --locked
```

Expect a signed debug APK at `.tandoor/debug/app/app-debug.apk` and two passing tests. Edit [`Greeting.kt`](engine/example/greeting/src/main/kotlin/tandoor/example/greeting/Greeting.kt), repeat the build and ask [`why`](engine/WHY.md) again to see what ran.

> **Two executables share a name.** `"$TD"` above is the standalone engine. The repository’s `./tandoor` and `./tandoorw` are Python tools for existing Gradle builds. Keep the absolute engine path when switching projects.

<details>
<summary>See the complete build file for the greeting library</summary>

The [project file](engine/example/tandoor.xdl) sets the SDK and Java defaults. The [library](engine/example/greeting/tandoor.xdl) declares its namespace and a test dependency from the [version catalog](engine/example/gradle/libs.versions.toml).

```text
androidLibrary {
  namespace "tandoor.example.greeting"

  testDependencies {
    unit { implementation [:libs.junit] }
  }
}
```

</details>

## Migration

| Starting point | Why choose Tandoor | When to keep your current build |
|:--|:--|:--|
| [Gradle](#from-gradle) | Import the resolved model, compare classpaths and build without Gradle. Or reuse configuration across CI runners. | Android Studio needs Gradle for full editor support, or a plugin performs work the importer cannot reproduce. |
| [Bazel](docs/migration.md#from-bazel) | Import the configured Kotlin or Java library and its local dependencies into a locked project. | The target depends on custom Starlark actions or remote execution. |
| [Buck2](docs/migration.md#from-buck2) | Turn a configured target into XDL and inspect the source mapping and rebuild decisions as JSON. | Your build relies on custom rules, transitions or a distributed execution service. |

### From Gradle

Use the engine from the quickstart in a **trusted, disposable checkout** of a working Android project with Kotlin 2.3+. Change `:app` and `debug` to match your project. Import executes the project’s Gradle scripts and writes `tandoor.xdl` files and `tandoor.lock` alongside them.

```sh
./gradlew :app:assembleDebug :app:testDebugUnitTest &&
  "$TD" import --variant debug &&
  "$TD" build :app --variant debug --locked &&
  "$TD" test :app --variant debug --locked --again
```

Stop on import differences. Even when classpaths match, DEX layout and generated classes can differ. Compare APK contents, test names and outcomes before switching a job. Keep Gradle for anything you haven’t verified.

[Import guide](.claude/skills/tandoor-import/SKILL.md) · [Android-only migration](engine/DESIGN.md#android-only-gradle-comparison) · [Known gaps](engine/GAPS.md)

### From Bazel or Buck2

Use the [quickstart](#quickstart) engine in a trusted workspace. Pick one supported target and run the matching command at the Bazel workspace root or Buck2 cell root.

```sh
# Bazel
"$TD" import --bazel //greeting:greeting --output ../greeting-tandoor

# Buck2
"$TD" import --buck2 //greeting:greeting --output ../greeting-tandoor
```

Replace `--output ../greeting-tandoor` with `--dry-run --json` to preview the conversion. Both paths run the original tool’s configured query. A full import copies selected sources, writes XDL and locks dependencies in a **new directory**. Build the copy from the original workspace with `(cd ../greeting-tandoor && "$TD" build :greeting --locked)`.

Start with a Kotlin or Java library. Simple Android targets need `--compile-sdk`. Add host tests explicitly with `--test-target`. Maven libraries, Java levels and annotation processors convert on their own. Custom rules and generated code can block conversion. Compare the outputs before switching CI.

**Tried on real code.** Copybara’s 113 Bazel modules import in one command, and 1,322 of their 1,330 class files match the original’s code, constants and signatures. The other 8 differ in redundant bridge methods, metadata or how a lambda is created. Across five public repositories, 147 of 252 sampled libraries convert. [See what works and what does not](docs/migration.md#tested-on-real-repositories).

[Bazel guide](docs/migration.md#from-bazel) · [Buck2 guide](docs/migration.md#from-buck2) · [Supported inputs](docs/migration.md#supported-inputs) · [Verification](docs/migration.md#verify-the-port)

### Keep Gradle

Use the companion when a fresh CI runner spends much of its time configuring Gradle. On DuckDuckGo, [setup for `:app:assemblePlayDebug`](docs/gradle.md#measured) fell from **57.9 s to 10.4 s** in a dry run excluding cache transfer. Gradle still runs the tasks. Skipping unaffected work is opt-in.

From the Tandoor repository root, use Python 3.9+ (3.11+ for version catalogs), Git and a project on Gradle 8.6+.

```sh
./tandoor doctor -p ../my-app
```

If `doctor` reports `STOP`, resolve the blocker first. Otherwise, measure one command on a temporary copy.

```sh
./tandoor spike -p ../my-app -- :app:assembleDebug
```

`spike` runs Gradle and writes `REPORT.md` and `share.json`. Add `--real` before `--` to time the full command.

[CI setup](docs/gradle.md#use-it-in-ci) · [Cache safety](docs/gradle.md#safety) · [Commands](docs/gradle.md#commands) · [Upgrade from Kiln](docs/gradle.md#upgrading-from-kiln)

## For agents

Give your agent [AGENTS.md](AGENTS.md), the [verification checklist](docs/migration.md#verify-the-port) and this prompt.

> Evaluate Tandoor for this repository. Identify the build tool and choose one representative target and its tests. Work in a disposable copy. Follow the matching Tandoor guide. Keep existing CI intact and stop on unsupported work. Report exact commands, artifact and test differences, warm median timings for the same edit, and what remains unverified.

| Engine command | What to inspect |
|:--|:--|
| `"$TD" show :app --json` | Effective module settings and their origins |
| `"$TD" build :app --locked --json` | Artifact paths, executed steps and timing |
| `"$TD" why :app --json` | Last successful build’s decisions and reasons |
| `"$TD" test :app --locked --again --json` | Fresh test results, failures and JUnit XML paths |

Check the engine’s exit code before using artifacts. For a project imported from Gradle, set `TANDOOR_STRICT_IMPORT=1` in CI to reject stale imports, accepted gaps and variant mismatches. It does not check copies from Bazel or Buck2. For those, repeat the [comparison](docs/migration.md#verify-the-port).

For a read-only Gradle assessment, run `./tandoor doctor -p ../my-app --json`. Inspect `ci_commands` and `findings`. A finding with `"level": "stop"` blocks the trial even when the command exits successfully.

---

[Engine binaries](engine/BINARIES.md) · [Kotlin Multiplatform](engine/KMP.md) · [Build cache](engine/CACHE.md) · [Gradle companion guide](docs/gradle.md) · [Gradle companion rollback](.claude/skills/tandoor-rollback/SKILL.md)
