# Profiling incremental builds on DuckDuckGo

The [incremental profile workflow](../.github/workflows/engine-profile.yml) runs weekly, on demand and on pull requests that change the harness or workflow. It builds the pinned DuckDuckGo `playDebug` variant, then compares three separate Kotlin edits with clean rebuilds. Download the `duckduckgo-profile` artifact for the JSON report. The workflow checks correctness. Runner load can affect elapsed time, so it has no speed threshold.

## Reproduce a run

Use JDK 21, Python 3.10 or newer and the Android SDK in `ANDROID_HOME`. Install platform 36, Build Tools 36.0.0, CMake 3.22.1 and NDKs 30.0.16248370 and 28.2.13676358. Run from the Tandoor repository on Linux or macOS.

```sh
cargo build --release --locked --manifest-path engine/Cargo.toml -p tandoor
export PATH="$PWD/engine/target/release:$PATH"
export GRADLE_OPTS="-Dorg.gradle.workers.max=4"
export TANDOOR_THREADS=3 TANDOOR_HEAP=6g
work=$(mktemp -d)
git init -q "$work/ddg"
git -C "$work/ddg" fetch --depth 1 https://github.com/duckduckgo/Android.git ab60c8c98e1cb9a130389416463ecaf555cec655
git -C "$work/ddg" checkout -q --detach FETCH_HEAD
export TANDOOR_STORE="$work/store" GRADLE_USER_HOME="$work/gradle"
python3 -u engine/tests/duckduckgo_profile.py "$work/ddg" --report "$work/profile.json"
```

Append `--modules app` or `--modules duckchat-impl common-utils` to focus a run. The harness clones the pinned checkout into a temporary folder and uses the [same strict migration](tests/duckduckgo_build.py) as the debug comparison. It replaces the imperative config patch task in that copy, disables the proprietary font and refuses any blocking import gap. The first build needs network access. Remove the temporary checkout and caches in `$work` once you have saved the report.

## Compare Kotlin recompilation fanout

Dispatch [DuckDuckGo incremental profile](../.github/workflows/engine-profile.yml) on the candidate branch with `fanout_baseline` set to a commit with the [same tracing support](WHY.md#measure-kotlin-recompilation-fanout). Leave it empty for the normal profile. The comparison runs on two hosts in opposite orders. Each host uses one pinned checkout and signing identity, a new warm server and fresh outputs per engine, and no action cache. Timings include tracing on both sides. Compare edits within each host and report undo separately.

The comparison applies the real app, DuckChat, warning, alias and wildcard edits with undo. It then changes defaulted parameter types on the [local race](tests/local_edits.py) call chain from app to DuckChat to common utilities, retaining the preceding signature changes. Each corresponding signed APK and the three modules' lookup files must match. A separate offline clean build checks the final cumulative state. The artifacts include per-step compiler and KSP timings, requested files, observed file counts per round and available direct reader counts. File counts exclude retries and missing observations in the summary.

## Profile local and downstream KSP work

Append `--modules common-utils --check-ksp` to check a dependency with many consumers, or `--metro --check-ksp` to include both app edits, DuckChat and the warning case. The check fails if the edited module or any downstream module runs or restores KSP for a body edit or the single alias edit. Wildcards and the combined case can still require KSP. The pinned import needs no [provider configuration](DESIGN.md#local-ksp-edits).

## Profile Metro edits and undo

Use the same setup and append `--metro` to the profiler command for a longer warm sequence. Use the same profiler revision with both release binaries. This mode includes a second edit to the same app method, a redundant `toString()` call in `AutoCompleteScorer`, an alias for `HorizontalDivider` and a wildcard import in DuckChat's `PastedTextSheet`. It also applies the edits together, using the first version of the app method. Every edit must compile its target. Import-only edits can produce identical bytecode.

The profiler checks every undo against the original signed APK. In this mode it checks the combined edit against one fresh offline build. The default mode still checks each of the three original edits separately. The JSON includes each compiler's reason and the eight longest steps per build. Look for exact restores, a Metro lookup retry or a full compilation for generated Kotlin delegation. A restored step still costs time to check and put the files back.

### Downstream KSP after a DuckChat edit

The `PdfPageContextResolver` edit changed one string in one class. Kotlin's member snapshot stayed identical. The class index changed because it includes string references. The module also contained 1,422 local or anonymous classes without an exported shape. Rejecting all of those rows prevented reuse even though every one stayed identical. The dependency check now requires exact equality for those rows and compares the exported declarations for the rest.

A focused replay verified that neither the edit nor its undo scheduled app KSP. The signed APK, generated files, schemas and normalized lookup rows matched `6b3cd42` at each step. DuckChat still needs the whole Kotlin compilation for generated delegation on the forward edit.

### Earlier local KSP measurements

One paired run compared `438a8a0` on main with `6b3cd42` on the PR. The same strict DuckDuckGo import, signing identity, JDK 21, three threads, 6 GiB heap and disabled action cache were used for both release binaries. Each used a fresh output directory, an initial build and a no-op before the timed edits. The table gives wall seconds and counts KSP steps on the edit, including restorations.

| Edit | Main | PR | Undo on main | Undo on PR | KSP steps on main | KSP steps on PR |
|---|---:|---:|---:|---:|---:|---:|
| App body | 29.19 | 16.72 | 14.47 | 3.89 | 1 | 0 |
| Second app body | 28.29 | 12.75 | 24.06 | 7.88 | 1 | 0 |
| DuckChat | 19.02 | 22.99 | 18.35 | 12.20 | 2 | 1 |
| Common utilities | 12.87 | 1.41 | 11.05 | 1.49 | 60 | 0 |
| App warning | 39.05 | 41.07 | 31.75 | 35.93 | 1 | 0 |
| App alias | 11.51 | 16.43 | 8.01 | 1.56 | 1 | 1 |
| DuckChat wildcard | 9.82 | 12.55 | 9.42 | 11.26 | 1 | 1 |
| Combined | 64.68 | 61.26 | 100.06 | 82.59 | 60 | 2 |

The seven individual edits took 149.74 s on main and 123.92 s on the PR, saving 25.82 s (17.2%). Undo took 117.11 s and 74.20 s, saving 42.91 s (36.6%). Together they saved 68.74 s (25.8%). Including the final combined edit and undo, the 16 warm builds took 431.59 s on main and 341.96 s on the PR, saving 89.63 s (20.8%). KSP steps fell from 254 to 10.

The five body edits ran 65 KSP steps on main and one on the PR. All five skipped KSP in the edited module. DuckChat still triggered downstream KSP in the app and a full Kotlin compilation in DuckChat for generated delegation. DuckChat, the warning and both import edits took longer on the PR in this sample. The shared Mac was under heavier load during the PR run. Initial builds took 168.85 s and 376.84 s and performed different amounts of shared snapshot and dex work, so these savings apply only to the warm sequence.

Across all 18 builds the signed APK and 1,529 generated files and schemas matched the corresponding main outputs. Both no-ops ran zero steps. Every undo reproduced the initial signed APK.

### Initial Metro measurements

One paired run compared `514e75d` with the initial verified Metro implementation on the pinned checkout. Both release binaries used the same strict import, signing identity, three threads, 6 GiB heap and disabled action cache on a shared 24 GiB Mac. Each had a dedicated server and fresh outputs. The numbers below are warm CLI wall times in seconds. Other jobs ran on the host. Treat these as a trace of the compiler decisions. Repeat on an idle machine for a speed estimate.

| Edit | Main | Branch | Undo on main | Undo on branch |
|---|---:|---:|---:|---:|
| App body | 34.28 | 16.54 | 17.39 | 4.17 |
| Second app body | 17.70 | 16.72 | 13.04 | 3.68 |
| DuckChat | 17.17 | 13.05 | 16.86 | 9.03 |
| Common utilities | 12.44 | 9.45 | 12.89 | 1.24 |
| App warning | 45.57 | 54.66 | 32.08 | 51.57 |
| App alias | 12.86 | 35.53 | 8.44 | 0.97 |
| DuckChat wildcard | 10.65 | 8.35 | 13.22 | 7.31 |

The seven edits totaled 150.67 s on main and 154.31 s on the branch. Their undos totaled 113.92 s and 77.98 s. Initial builds took 206.09 s and 295.80 s with different shared-store work. Both unchanged builds ran zero steps. All edited and restored APKs matched across binaries.

The combined edit is separate from those totals. It reused work from earlier edits. It took 94.50 s on main and 40.76 s on the branch, which restored 58 KSP outputs. The combined signed APK matched an independent offline clean build byte for byte. A separate check of the saved lookup records found identical hashes in all 1,776 source rows across the three edited modules after normalizing output paths.

### Follow-up on Metro retries and KSP invalidation

A focused run compared the earlier PR build (`8e160a6`) and the updated release binary on the same strict `playDebug` import. Each run used a fresh output directory and one warm server with three threads, a 6 GiB heap and the action cache disabled. After the initial build and a no-op, the harness applied the profiler's common-utils, alias and warning edits in that order, undoing each before the next. The numbers are wall seconds from one run per version on a shared Mac. Host load varied.

| Edit | Earlier PR | Updated | What changed |
|---|---:|---:|---|
| Common utilities | 15.06 | 1.91 | KSP ran in the edited module only, down from 60 modules. |
| App alias | 43.16 | 12.77 | Kotlin verified the import and local receiver probes without a full retry. |
| App warning | 63.78 | 26.34 | Kotlin kept the unrelated `Uri.toString` read and emitted the warning once without a full retry. |

These three edits totaled 122.00 s before and 41.02 s after. The two runs produced identical signed APKs, source diagnostics for the edited scorer and normalized lookup rows for the three profiled modules at each step. All 1,431 generated files and schemas in the 59 skipped downstream modules matched the baseline rerun. This earlier run used four pinned processor sets.

The profiler summary now counts KSP steps across modules, including restorations, and full retries after Metro lookup checks. In these runs DuckChat still recompiled the whole module for its generated delegates.

## What the numbers mean

- **Initial** uses fresh project outputs. **Unchanged** must run zero steps and return the identical signed APK. Both use the same dedicated Tandoor server as the edits.
- **Edit** changes one explicitly typed function body in `DividerAdapter`, `PdfPageContextResolver` or `ActivePlugin`. Its module must recompile and the APK must change. **Undo** restores the original bytes and must reproduce the initial APK before another file changes.
- **Clean** repeats each default edit or the combined Metro edit offline with a fresh output tree and a new server after the warm sequence ends. The lock, signing identity and shared store remain the same. The incremental and clean APK SHA-256 digests must match for every edit.
- **seconds** measures the CLI call, excluding import, server startup and APK hashing. **peak_rss_kib** samples the Tandoor server and its descendants, including the compiler JVM, via `ps` every 250 ms. Sampling can miss short spikes and shared pages can be counted more than once. This is process memory, not live Java heap usage.
- **compilers** lists Kotlin and KSP steps that ran and flags previous outputs restored by Tandoor. Compare the steps with the initial build to see which were skipped. Kotlin timing includes Metro when enabled. The `delegation_fallback` field marks full compilation for generated delegates. The app edit fails if its three external delegates force that fallback. Kotlin timings include other compiler work alongside Metro. Parallel step durations can overlap.

For before and after comparisons, keep the checkout, module order, CLI arguments, toolchain, cache state and host resources the same. Use fresh reports and multiple runs for each Tandoor binary. Compare the same edit in each report and check both hashes before drawing conclusions. The first build may include downloads and shared dex work.

## Interpreting generated Kotlin delegation

Kotlin can emit delegated methods in a different order when a local interface comes from a previous build's class files. To preserve clean APK bytes, an incremental compile includes the local sources of the delegated interfaces and their supertypes. Outside Metro, Tandoor explicitly includes the wrappers too. With Metro, Kotlin determines which wrappers to recompile. Marking an unchanged wrapper as modified can invalidate the whole dependency graph. Tandoor finds these sources by the names of the types, so a name that is declared twice brings both files. When it cannot tell which interface a wrapper uses, it compiles the whole module. Look for `full compilation for generated Kotlin delegation` in the Kotlin step's `why` field in `tandoor build --json`.

This covers simple delegates such as `class Wrapper(x: Api) : Api by x`, with an interface of the module or of a dependency. Generic delegates, import aliases and other syntax keep the fallback. Ordinary typed `by lazy` properties and comments alone do not trigger it. The [KSP fixture](tests/ksp_edits.py) exercises both local and imported delegates with `--custom`, and the [delegation fixture](tests/ksp_delegates.py) edits modules with and without Metro. Both compare incremental outputs with clean builds.

## Threads and heap

The profiling command pins `TANDOOR_HEAP=6g` to keep runs comparable. Unset it to exercise automatic selection. At worker startup Tandoor uses the smaller of physical RAM and the hard limits it can read for the current cgroup and its visible parents. This covers nested systemd scopes and CI jobs using cgroup v2 (`memory.max`) or v1 (`memory.limit_in_bytes`). An unlimited child can still inherit a lower parent limit.

The number of CPUs respects the affinity mask and the CPU quota of cgroup v1 and v2. From these sizes Tandoor chooses:

| Setting | Choice |
|---|---|
| Threads | One per CPU, but at most one per GiB of memory |
| Heap, 15 GiB or more, on Linux, in a build that keeps no server, with 10 GiB free | 6 GiB |
| Heap, 15 GiB or more, elsewhere | 6 GiB with at least 200 production modules, otherwise 3 GiB |
| Heap, 6 to 15 GiB | 3 GiB |
| Heap, less than 6 GiB | Half of the memory, but at least 1 GiB |

So a hosted Linux runner with 4 CPUs and 16 GB gets four threads and 6 GiB without any variable. [Measurements](HOSTED-BENCHMARKS.md#settings-chosen-by-tandoor) compare that with the same values set by hand. A Mac and a server that stays between builds share the machine with an editor and an emulator, so they keep the smaller heap. The JVM and native tools need additional memory outside the heap.

`TANDOOR_THREADS` and `TANDOOR_HEAP` take precedence over everything detected. An empty value counts as unset. `settings` in the output of `tandoor build --json`, and a line with `--steps`, say what a build used and whether it came from a variable or the machine.

The heap also decides how many steps run together. Every step states how much memory it needs, 450 MB for a Kotlin compilation, and together they may need 2600 MB with a heap of up to 3 GiB. A larger heap raises this in proportion, to 5200 MB at 6 GiB, so that up to eleven Kotlin compilations fit instead of five. `TANDOOR_THREADS` still limits the number of steps, and R8 still runs alone.
