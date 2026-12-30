# Hosted Android benchmarks

Run the Android migration gate workflow on GitHub with suite `debug`,
`optimized`, `lint`, `lint-reads`, `restore`, `tune`, `r8`, `device`, `defaults`,
`unsigned` or `all`. The nightly schedule measures debug on the
default branch. Pull requests run synthetic checks only. Each comparison runs on a
fresh GitHub-hosted Ubuntu runner. No credentials or local HomeSafe files
are needed. The Gradle comparisons use HomeSafe
[`5c903fa`](https://github.com/codeAbode87/HomeSafe/commit/5c903fafb2c5d3898e03519ec8501ad559c2d217),
the last revision with both Android build definitions.

Debug compares the checked-out Tandoor against the project's Gradle wrapper.
Both get Zulu 21, two workers, a 4 GiB heap and an untimed online dependency
preparation. The same source archive, SDK, wrapper and locked Tandoor inputs
are used for both pairs. Measurements are offline with output caches disabled.
Cold means an empty project output tree with dependencies already available.
Warm repeats the command unchanged. Incremental adds a Kotlin class to core-model.
Each command starts a new process. The gate compares the APKs, checks the added
class and verifies byte parity against a clean Tandoor rebuild after the edit.

Optimized uses the same protocol for `benchmarkRelease`, with four workers
and a 6 GiB heap on each side. Gradle runs `:androidApp:assembleBenchmarkRelease`
with `--no-daemon --max-workers=4 --no-build-cache`, in-process Kotlin and
Parallel GC. The project's configuration cache remains enabled. Tandoor runs
`build :androidApp --variant benchmarkRelease --once --locked` with
`TANDOOR_CACHE=off`. Both use `--offline` after preparation. Each pair starts
with fresh project directories and retains dependency stores. Warm and
incremental commands keep the preceding project outputs.

Both APKs use the tracked debug key and the reviewed fake startup fixture.
The incremental edit adds a Kotlin class to the app with `@Keep` so R8 has
to retain it. The gate checks the class, signer, alignment, profileable
manifest, fixture in DEX, obfuscation, R8 class inventories and baseline
profiles. It also checks that a clean Tandoor rebuild reproduces the edited
APK byte for byte. This is a static comparison. It does not measure startup.

Lint compares the branch it is started on with the last commit before lint kept
its results, on the same published source, and requires matching reports. See
[lint that skips](#lint-that-skips). `lint-reads` measures no time. It checks with
strace that everything lint reads decides whether it runs again.
Restore compares two pinned engines using the public release
example with separate action cache keys, so future changes to the default branch
do not change the candidates.

Only aggregate measurements, per-run numbers and hashes are archived.
Debug and lint report median elapsed time and the largest individual process
RSS observed by GNU time, which can understate total concurrent memory.
A time or memory increase over 10% produces a warning. Two alternating pairs
are a screening measurement. Repeat on another runner before attributing a
small change to the engine. Correctness failures stop the run.

## Optimized Gradle comparison

In the [two-pair run](https://github.com/aglose/tandoor/actions/runs/52772300491)
on a four-CPU Ubuntu runner, the wrapper ran first in pair 1 and Tandoor
(`532531f`) first in pair 2. Both used Zulu 21. Gradle used its normal
tiered compilation. Tandoor used C1 with a separate tiered JVM for R8.
The parity checks passed for every phase. Gradle and Tandoor APKs differ
in bytes. The two clean Tandoor APKs matched each other, and so did the two
edited ones.

| Phase | Gradle seconds (1 / 2) | Tandoor seconds (1 / 2) | Gradle median | Tandoor median | Time change |
|---|---:|---:|---:|---:|---:|
| Cold | 361.122 / 365.766 | 282.651 / 286.028 | 363.44 | 284.34 | -21.8% |
| Warm | 8.407 / 8.215 | 1.669 / 1.312 | 8.31 | 1.49 | -82.1% |
| Incremental | 199.426 / 203.032 | 182.022 / 185.205 | 201.23 | 183.61 | -8.8% |

The original job reported peak process RSS of 112 / 902 / 111 MiB for
Gradle and 5207 / 27 / 4259 MiB for Tandoor (cold / warm / incremental).
GNU time can miss Gradle's single-use build JVM even with `--no-daemon`.
The cold and incremental readings are consistent with measuring the wrapper
alone. These measurements cannot establish which builder uses less memory.
The optimized summary now omits the RSS comparison and keeps the raw values
in the metrics file.

## Tuning

Suite `tune` compares thread, heap and JIT settings for clean debug and optimized
builds. Its eight jobs run side by side, and each builds with every setting on one
runner, in a rotated order. Every APK must have the same bytes. Compare settings only
within a job: identical builds took from 102 to 190 seconds on different runners.
On four-core runners with 16 GB, against two threads and a 3 GiB heap:

| Settings | Debug, four runners | Optimized, first two runners |
|---|---:|---:|
| 4 threads, 3 GiB | 3 to 10% less time | 10 to 11% less |
| 4 threads, 6 GiB | 5 to 13% less | 17 to 18% less |
| 4 threads, 6 GiB, C2 | 12 to 27% more | 12 to 16% less |

At 6 GiB at least 7.5 GiB of the machine's memory was left. Java's thorough compiler
(C2) shortens R8 itself but costs more in the Kotlin compiler, so C1 stays the default
for Kotlin in a process that builds once.

## Settings chosen by Tandoor

Suite `defaults` compares unset `TANDOOR_THREADS` and `TANDOOR_HEAP` with the tuned
values set by hand. The [eight-runner experiment](https://github.com/aglose/tandoor/actions/runs/52830414319)
used engine `5e34f03`, HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa)
and Temurin 21. Each runner made alternating pairs of clean, offline builds with the
action cache off. Without variables Tandoor chose four threads and 6 GiB on all six
whole runners, which reported 15,701 or 15,983 MiB, and the job checks that. Before this
change it chose 3 GiB for HomeSafe, which [took longer](#tuning).

On runners 3 the timed builds ran in a systemd scope (cgroup v2) with `CPUQuota=200%`,
`MemoryMax=7G` and no swap. There Tandoor saw 2 CPUs and 7,168 MiB and chose two threads
and 3 GiB, the same as before this change. The kernel killed nothing.

Values are set by hand / unset. RSS is the largest single process, and available memory
is the minimum of the whole machine, also for the builds in a scope.

| Build | Runner and pair | First | Wall (s) | Change | Peak RSS (MiB) | Available (MiB) |
|---|---|---|---:|---:|---:|---:|
| [Debug](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445155) | 0.1 | set | 186.1 / 186.3 | +0.1% | 6363 / 6385 | 8579 / 8568 |
| Debug | 0.2 | unset | 185.8 / 186.7 | +0.5% | 6427 / 6395 | 8535 / 8548 |
| Debug | 0.3 | set | 185.2 / 186.3 | +0.6% | 6395 / 6412 | 8552 / 8534 |
| [Debug](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445396) | 1.1 | unset | 118.2 / 118.0 | -0.1% | 6399 / 6389 | 8294 / 8295 |
| Debug | 1.2 | set | 120.5 / 121.3 | +0.7% | 6374 / 6405 | 8324 / 8295 |
| Debug | 1.3 | unset | 121.9 / 119.7 | -1.8% | 6424 / 6427 | 8280 / 8251 |
| [Debug](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445225) | 2.1 | set | 116.4 / 115.1 | -1.1% | 6462 / 6442 | 8228 / 8247 |
| Debug | 2.2 | unset | 114.9 / 115.9 | +0.9% | 6417 / 6377 | 8280 / 8325 |
| Debug | 2.3 | set | 115.6 / 115.3 | -0.2% | 6365 / 6389 | 8334 / 8287 |
| [Debug, 2 CPUs and 7 GB](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445319) | 3.1 | unset | 248.0 / 248.3 | +0.1% | 3734 / 3745 | 11261 / 11249 |
| Debug, 2 CPUs and 7 GB | 3.2 | set | 248.9 / 247.1 | -0.7% | 3742 / 3759 | 11252 / 11227 |
| [Optimized](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538444852) | 0.1 | set | 401.8 / 398.1 | -0.9% | 5187 / 5231 | 9746 / 9710 |
| Optimized | 0.2 | unset | 398.6 / 409.6 | +2.8% | 5162 / 5157 | 9784 / 9782 |
| Optimized | 0.3 | set | 398.0 / 406.2 | +2.1% | 5217 / 5091 | 9723 / 9815 |
| [Optimized](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445308) | 1.1 | unset | 397.3 / 397.3 | +0.0% | 5135 / 5248 | 9788 / 9698 |
| Optimized | 1.2 | set | 390.7 / 397.0 | +1.6% | 5233 / 5137 | 9679 / 9793 |
| Optimized | 1.3 | unset | 396.4 / 395.7 | -0.2% | 5249 / 5158 | 9668 / 9759 |
| [Optimized](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445009) | 2.1 | set | 332.1 / 325.5 | -2.0% | 5154 / 5150 | 9790 / 9795 |
| Optimized | 2.2 | unset | 329.5 / 328.1 | -0.4% | 5217 / 5191 | 9728 / 9754 |
| Optimized | 2.3 | set | 332.9 / 333.8 | +0.3% | 5166 / 5159 | 9778 / 9770 |
| [Optimized, 2 CPUs and 7 GB](https://github.com/aglose/tandoor/actions/runs/52830414319/job/163538445371) | 3.1 | unset | 507.0 / 495.6 | -2.2% | 3775 / 3753 | 11160 / 11191 |
| Optimized, 2 CPUs and 7 GB | 3.2 | set | 510.0 / 514.7 | +0.9% | 3740 / 3739 | 11158 / 11191 |

Both sides run with the same settings, so the differences of -2.2 to +2.8% show the
noise between runs and not a gain. All debug APKs on the four runners had one SHA-256
digest, and so had all optimized ones.

Not measured: the 6 GiB heap on larger runners or in projects smaller than HomeSafe, real
cgroup v1 machines (unit tests cover their limits), less than 7 GB, and Macs, whose
choice did not change.

## Isolating R8

Suite `r8` uses the tuning fixture, HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa)
and Temurin 21. Each of four fresh runners builds three alternating pairs of
clean `benchmarkRelease` APKs offline after an untimed preparation. Two start
with the original engine and two with the changed engine. Both get four
threads and a 6 GiB heap. Every APK on a runner must have identical bytes.

Wall time includes process startup and shutdown. The shrink step includes
worker replacement and R8 processing. Peak RSS is the largest single process
in each command. The minimum available memory sampled across the machine
every half second also covers concurrent processes.

The [four-runner experiment](https://github.com/aglose/tandoor/actions/runs/52772118825)
compared `ff1650e` (one C1 JVM) with `f0d70e4` (C1 for compilation, a separate
tiered JVM for R8). On each runner the median paired reduction in wall time
exceeded 12%, above the 3% threshold for keeping the change. All 24 measured
APKs and the four preparation APKs had the same SHA-256 digest,
`cda873a2a63d20ed5cfcbdc4df761fbb5f6ae037e0d2ee2a1b8310fb10bf4853`.

Each cell shows the original and changed engine, in that order. Times are
medians in seconds, RSS is the maximum and available memory is the minimum
in MiB. Percentage changes are medians of the three within-pair changes.

| Runner | Wall (s) | Wall change | Shrink (s) | Shrink change | Peak RSS | Available |
|---|---:|---:|---:|---:|---:|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339302626) | 304.0 / 265.9 | -12.4% | 190.3 / 154.0 | -19.1% | 6912 / 5213 | 7728 / 9436 |
| [1](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339302884) | 345.0 / 296.9 | -13.6% | 219.7 / 171.8 | -20.6% | 6916 / 5245 | 8018 / 9688 |
| [2](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339303027) | 331.5 / 289.4 | -13.6% | 211.3 / 168.7 | -21.2% | 6952 / 5258 | 8000 / 9673 |
| [3](https://github.com/aglose/tandoor/actions/runs/52772118825/job/163339302722) | 398.6 / 339.0 | -15.0% | 252.2 / 194.4 | -22.9% | 6913 / 5213 | 7992 / 9674 |

<details>
<summary>All three pairs on each runner</summary>

The first column gives the runner and pair number. Values remain in
original / changed order even when the split JVM ran first.

| Pair | First | Wall (s) | Wall change | Shrink (s) | Peak RSS (MiB) | Available (MiB) |
|---|---|---:|---:|---:|---:|---:|
| 0.1 | C1 | 304.022 / 267.877 | -11.9% | 191.2 / 156.1 | 6908 / 5213 | 7742 / 9436 |
| 0.2 | split | 304.822 / 265.922 | -12.8% | 190.3 / 154.0 | 6912 / 5179 | 7728 / 9479 |
| 0.3 | C1 | 297.766 / 260.847 | -12.4% | 186.8 / 148.7 | 6673 / 5125 | 7972 / 9536 |
| 1.1 | split | 345.360 / 292.851 | -15.2% | 219.7 / 169.7 | 6908 / 5188 | 8038 / 9768 |
| 1.2 | C1 | 345.000 / 300.150 | -13.0% | 220.5 / 175.3 | 6916 / 5245 | 8018 / 9688 |
| 1.3 | split | 343.588 / 296.855 | -13.6% | 216.5 / 171.8 | 6889 / 5152 | 8068 / 9790 |
| 2.1 | C1 | 331.470 / 286.373 | -13.6% | 211.3 / 165.7 | 6906 / 5258 | 8048 / 9673 |
| 2.2 | split | 337.369 / 291.276 | -13.7% | 215.4 / 169.7 | 6881 / 5167 | 8074 / 9790 |
| 2.3 | C1 | 327.792 / 289.419 | -11.7% | 207.6 / 168.7 | 6952 / 5048 | 8000 / 9912 |
| 3.1 | split | 397.749 / 341.394 | -14.2% | 252.0 / 195.9 | 6900 / 5175 | 7993 / 9740 |
| 3.2 | C1 | 398.653 / 336.944 | -15.5% | 253.5 / 192.6 | 6889 / 5118 | 8000 / 9777 |
| 3.3 | split | 398.608 / 338.995 | -15.0% | 252.2 / 194.4 | 6913 / 5213 | 7992 / 9674 |

</details>

For a one-shot build, Tandoor waits for the compiler JVM to exit before
starting R8 and starts a fresh C1 JVM only if later steps need it. The
resident server already allows C2 and keeps its shared JVM. A cache hit
bypasses the switch. This experiment measures clean, optimized builds of
one app. Smaller shrink jobs may recover less than the extra startup cost.

## Lint that skips

Tandoor used to analyse all 17 lint reports of HomeSafe again on every run. The
table compares that engine with one that keeps results, on three fresh four-CPU
runners with two alternating pairs each. Both use `TANDOOR_THREADS=2`, a 4 GiB
heap, `--offline` and no action cache. Clean means without Tandoor's outputs. Each
edit adds one Kotlin file with a finding to a module and follows the phase above
it. Seconds are pair 1 / pair 2, and the change is that of their medians. RSS is
the largest single process in any run of the phase, original / changed.

| Runner | Phase | Original (s) | Changed (s) | Change | Reports analysed | Peak RSS (MiB) |
|---|---|---:|---:|---:|---:|---:|
| [1](https://github.com/aglose/tandoor/actions/runs/52786647570) | Clean | 292.4 / 286.8 | 292.9 / 289.6 | +0.6% | 17 | 4640 / 4430 |
| 1 | Nothing changed | 158.5 / 155.4 | 0.6 / 0.6 | -99.6% | 0 | 3747 / 30 |
| 1 | Edit in `features/atlas` | 176.8 / 172.0 | 52.6 / 51.1 | -70.3% | 3 | 3737 / 1934 |
| 1 | Edit in `core-model` | 170.4 / 168.8 | 143.3 / 142.3 | -15.8% | 14 | 3718 / 3732 |
| [2](https://github.com/aglose/tandoor/actions/runs/52786660234) | Clean | 195.2 / 206.0 | 196.3 / 210.3 | +1.3% | 17 | 4654 / 4621 |
| 2 | Nothing changed | 109.0 / 114.8 | 0.5 / 0.6 | -99.5% | 0 | 3728 / 30 |
| 2 | Edit in `features/atlas` | 122.4 / 126.4 | 36.3 / 39.9 | -69.4% | 3 | 3681 / 1990 |
| 2 | Edit in `core-model` | 116.3 / 119.6 | 100.8 / 108.4 | -11.3% | 14 | 3710 / 3728 |
| [3](https://github.com/aglose/tandoor/actions/runs/52776373041) | Clean | 265.7 / 285.7 | 269.3 / 281.1 | -0.2% | 17 | 4451 / 4636 |
| 3 | Nothing changed | 145.4 / 155.6 | 0.5 / 0.6 | -99.6% | 0 | 3681 / 30 |
| 3 | Edit in `features/atlas` | 159.4 / 171.1 | 47.4 / 51.5 | -70.1% | 3 | 3762 / 2013 |
| 3 | Edit in `core-model` | 156.8 / 164.2 | 127.2 / 139.0 | -17.1% | 14 | 3715 / 3676 |

A run without a change starts no Java at all. An edit in
`features/atlas` reruns three reports. Most modules use `core-model`, so an edit
there reruns 14 and saves little. A clean run differs by -0.2 to +1.3%, within
the 1 to 8% between two identical runs on one runner.

In every phase both engines wrote the same bytes into all report files, and the
original engine analyses everything each time. A clean run after both edits gave
the same bytes again. Runners 1 and 2 ran `022a5d6` against `1517883`, runner 3 the
older `37e052d` against `ff1650e`. Later commits put a few more files on the list
that decides whether lint runs and give lint its name in the descriptor. They were
not timed again.

Not measured: lint results restored from the action cache on another runner, runs
without `--offline`, and projects with one combined report, which runs as a whole.

## Assembling device tests together

The [initial trace](https://github.com/aglose/tandoor/actions/runs/52811013071)
took 250.09 s including dependency preparation. Across 12 test modules,
no two modules' test compilation, resource link, dex or APK steps overlapped.
For example, finance finished packaging at 219.33 s, fitness started compiling
at 219.42 s and finished packaging at 229.05 s, then home started at 229.09 s.
Times in traces start at the first scheduler invocation.

Suite `device` compares `2532fdb` with the dispatched engine using HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa).
The [four-runner comparison](https://github.com/aglose/tandoor/actions/runs/52812879599)
used `ac1eaf0`, Temurin 21, four CPUs, four threads and a 6 GiB heap.
Both binaries recorded the scheduler's existing step timings after the workers
joined. The benchmark retained only numbered test steps, timings, memory and
hashes. It used the project's public debug key for all APKs.

After an untimed online preparation, each invocation ran
`device-test` with all 12 modules, `--variant debug --assemble-only --locked --offline --json`
and the action cache off. Cold starts with an empty project output tree and the
dependency store populated. Unchanged repeats that command in a new process.
After-app starts with an empty output tree, builds `:androidApp` with the same
binary, then times only device assembly. Each runner reversed the order for
the second pair. Even-numbered runners started with the original engine.

In runner 0's first cold pair the peak number of test modules compiling
Kotlin at once rose from one to four. Up to four test dex steps, two resource
links and two APK writes also overlapped within their respective step kinds.
The following Kotlin intervals show the change in seconds.

| Module | Original | Shared plan |
|---|---:|---:|
| finance | 245.43–253.82 | 164.66–178.76 |
| fitness | 254.93–266.62 | 162.01–182.41 |
| home | 268.25–278.41 | 165.11–182.86 |

Wall time includes startup and shutdown. Memory columns give original / shared
in MiB. GNU time reports the largest individual process RSS. Available memory
is the machine-wide minimum sampled every half second.

| Runner | Phase | Pair | Original (s) | Shared (s) | Change | Peak RSS | Available |
|---|---|---:|---:|---:|---:|---:|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878271) | Cold | 1 | 295.301 | 228.714 | -22.5% | 6860 / 6996 | 8037 / 7819 |
| 0 | Cold | 2 | 296.927 | 231.489 | -22.0% | 6945 / 6985 | 7930 / 7856 |
| [1](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878888) | Cold | 1 | 194.382 | 154.134 | -20.7% | 6838 / 7046 | 8096 / 7818 |
| 1 | Cold | 2 | 194.934 | 153.736 | -21.1% | 6771 / 6987 | 8140 / 7852 |
| [2](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878994) | After-app | 1 | 69.231 | 38.860 | -43.9% | 3161 / 3903 | 11507 / 10710 |
| 2 | After-app | 2 | 69.230 | 38.999 | -43.7% | 3192 / 4024 | 11425 / 10553 |
| [3](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878816) | After-app | 1 | 73.130 | 41.036 | -43.9% | 3154 / 4056 | 11781 / 10833 |
| 3 | After-app | 2 | 72.216 | 42.228 | -41.5% | 3129 / 4025 | 11831 / 10829 |
| [0](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878271) | Unchanged | 1 | 0.812 | 0.433 | -46.7% | 36 / 67 | 14817 / 14761 |
| 0 | Unchanged | 2 | 0.893 | 0.439 | -50.8% | 35 / 67 | 14725 / 14698 |
| [1](https://github.com/aglose/tandoor/actions/runs/52812879599/job/163478878888) | Unchanged | 1 | 0.678 | 0.350 | -48.4% | 36 / 68 | 14729 / 14642 |
| 1 | Unchanged | 2 | 0.721 | 0.351 | -51.3% | 35 / 67 | 14831 / 14851 |

Median within-pair reductions were 21.6% cold, 43.8% after the app build
and 49.6% unchanged. The last saves less than half a second. Parallel work
increased peak RSS, especially after the app build (up to 4056 MiB, up from
3192 MiB). At least 7818 MiB remained available in every measured invocation.

All 24 measured invocations matched the preparation builds byte for byte
for the app and 12 test APKs. The four sets of 13 SHA-256 values also matched
across runners. Every lock file stayed unchanged. The timings exclude later
changes to share the heap setting and record the worker PID across variant
folders, reuse the plan's D8 key and simplify diagnostics. This fixture uses
one debug variant. It measures assembly only, excluding installation and tests.
