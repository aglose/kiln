# Hosted Android benchmarks

Run the Android migration gate workflow on GitHub with suite `debug`,
`optimized`, `lint`, `lint-reads`, `restore`, `tune`, `r8`, `device`,
`clean` or `all`. The nightly schedule measures debug on the default branch. Pull requests run synthetic checks only. Each comparison runs on a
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

## Optimized builds after a Kotlin edit

The original Gradle comparison recorded wall times, so the [step profile](https://github.com/aglose/tandoor/actions/runs/52810963243)
repeated the cold build and the same `@Keep` edit on a fresh runner. This used
the dual-build revision, Zulu 21, four workers, a 6 GiB heap, an offline store
and no action cache. The times below belong to that runner alone. Both APK
hashes matched their counterparts in the original comparison.

| Elapsed seconds | Cold | Edit |
|---|---:|---:|
| Before shrink | 119.224 | 8.450 |
| Shrink, including worker replacement | 183.808 | 193.685 |
| From shrink completion to the end of the graph | 7.505 | 11.281 |
| Outside the scheduled graph | 0.068 | 0.087 |
| Whole command | 310.605 | 213.503 |
| Longest dependency path | 310.536 | 213.415 |

On the edit, R8 occupied 91% of wall time. The critical path went through
app Kotlin (6.34 s), javac (0.11 s), profile rule expansion (1.95 s), shrink,
library dex (1.98 s), Compose mapping (8.82 s) and APK packaging (0.48 s).
On the cold build, eight dependent Kotlin steps accounted for 116.92 s on
the critical path. The gap between the longest dependency path and elapsed
graph time was under 0.01 s in both builds. The baseline profile already
ran alongside Compose mapping. This APK path had no bundle, separate
global synthetics or vital lint work. Optimized resource shrinking is
inside R8.

<details>
<summary>Time summed across scheduled steps, including checks for unchanged inputs</summary>

Parallel work overlaps. Counts cover scheduled nodes, including ones that
only checked their inputs. Times are seconds.

| Step | Count | Cold | Edit |
|---|---:|---:|---:|
| Library resources | 64 | 0.020 | 0.018 |
| Generate | 17 | 0.142 | 0.040 |
| Resources | 17 | 0.026 | 0.003 |
| Manifest | 17 | 0.531 | 0.003 |
| KSP | 1 | 9.059 | 0.003 |
| Kotlin | 17 | 268.163 | 6.367 |
| javac | 17 | 0.383 | 0.114 |
| Other | 1 | 0.002 | 0.000 |
| Link | 1 | 0.285 | 0.013 |
| Java file merge | 1 | 0.039 | 0.009 |
| Profile rules | 1 | 1.784 | 1.947 |
| Shrink | 1 | 183.808 | 193.685 |
| Library dex | 1 | 0.059 | 1.984 |
| Small resources | 1 | 0.081 | 0.000 |
| Compose mapping | 1 | 7.207 | 8.817 |
| Profile | 1 | 0.490 | 0.479 |
| APK | 1 | 0.238 | 0.481 |

</details>

The [instrumented revision](https://github.com/aglose/tandoor/commit/a9c477c09319922b9e29d68ceaa009d788fdba03)
recorded dependency edges and elapsed step times. It sampled the active
worker's Linux CPU counters every 250 ms and summed JVM pause durations.
Each command started three JVMs. On the edit the first used 13.72 CPU-seconds
before shrink and the last used 7.99 CPU-seconds after shrink. Although
three scheduler slots stayed idle during shrink, R8 itself used about 3.7
of four CPUs. Its JVM used 713.01 CPU-seconds, including 239.43 for C2,
16.70 for C1, 384.86 for the R8 pool and 27.22 for GC threads. GC pauses
totaled 8.09 seconds. Cold shrink used 676.44 CPU-seconds, including 234.93
for C2, with 7.59 seconds of GC pauses.

### R8 settings tried

In the [screening run](https://github.com/aglose/tandoor/actions/runs/52814573441)
each job restored the same pre-edit project outputs before each invocation,
then rebuilt with the kept class added. Only R8's JVM or pool changed. Each
job tried four alternatives once, with unchanged runs at the beginning and
end. Changes below compare wall time with the mean of those two controls
on that runner. All 24 edited APKs had the same bytes.

Limiting the bytecode size of frequently inlined methods to 100 bytes
(`-XX:FreqInlineSize=100`) gave the largest reduction in the screen. C2 CPU
time fell from 210 to 152 seconds on that runner. Delaying tier 4 compilation
also looked promising, but limiting the number of compiler threads actually
slowed the build. Enlarging the young generation cost about 1 GiB of extra
peak RSS. The other pool sizes and work stealing saved at most 1.1%.
Only the inlining limit went on to paired verification.

Time from JVM startup through preparing the R8 command was 0.43–0.73 s.
This excludes work R8 does inside `R8.run`, including reading library jars.
Even eliminating all the measured setup time would save less than 0.5%.
We left class loading, archive handling and the class-file inputs unchanged.

<details>
<summary>All screening measurements by runner</summary>

Wall and shrink are seconds, RSS is the largest individual process in MiB,
and C2 is sampled CPU-seconds in the shrink JVM. The [experiment code](https://github.com/aglose/tandoor/commit/16594fe)
records the exact options. Tier 4 multipliers scale the invocation, minimum
invocation, compile and back-edge thresholds together.

| Runner | R8 change | Wall | Wall change | Shrink | C2 CPU | Peak RSS |
|---|---|---:|---:|---:|---:|---:|
| [gc](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602261) | Control before | 177.412 | — | 163.459 | 195.28 | 4251 |
| gc | Initial heap 6 GiB | 175.447 | -0.1% | 161.507 | 197.77 | 4307 |
| gc | 2 parallel GC threads | 175.023 | -0.4% | 161.199 | 192.48 | 4263 |
| gc | NewRatio=1 | 168.803 | -3.9% | 155.300 | 189.98 | 5285 |
| gc | G1 GC | 186.272 | +6.0% | 172.733 | 209.59 | 3968 |
| gc | Control after | 173.942 | — | 160.319 | 194.72 | 4286 |
| [inlining](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602638) | Control before | 185.116 | — | 168.093 | 212.82 | 4255 |
| inlining | MaxInlineLevel=6 | 182.625 | -0.5% | 165.636 | 198.65 | 4261 |
| inlining | FreqInlineSize=100 | 167.892 | -8.5% | 149.736 | 152.49 | 4230 |
| inlining | Tier 4 ×16 | 172.534 | -6.0% | 155.787 | 156.52 | 4246 |
| inlining | CompileThresholdScaling=4 | 178.602 | -2.7% | 162.103 | 189.59 | 4239 |
| inlining | Control after | 181.981 | — | 165.291 | 206.49 | 4256 |
| [jit](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602431) | Control before | 233.344 | — | 215.283 | 272.98 | 4253 |
| jit | Tier 4 ×2 | 232.416 | +0.1% | 214.344 | 260.71 | 4233 |
| jit | Tier 4 ×4 | 229.074 | -1.3% | 211.023 | 249.45 | 4239 |
| jit | Tier 4 ×8 | 224.309 | -3.4% | 206.348 | 224.17 | 4250 |
| jit | CICompilerCount=2 | 242.196 | +4.3% | 223.978 | 186.23 | 4210 |
| jit | Control after | 230.958 | — | 212.937 | 266.28 | 4241 |
| [pool](https://github.com/aglose/tandoor/actions/runs/52814573441/job/163484602311) | Control before | 175.765 | — | 161.970 | 194.39 | 4274 |
| pool | 3 workers | 174.999 | -1.0% | 161.282 | 206.47 | 4267 |
| pool | 2 workers | 182.543 | +3.2% | 168.633 | 216.01 | 4283 |
| pool | Work stealing, 4 workers | 174.905 | -1.1% | 161.016 | 197.48 | 4281 |
| pool | 6 workers | 179.593 | +1.6% | 165.588 | 188.39 | 4260 |
| pool | Control after | 177.912 | — | 163.906 | 197.75 | 4282 |

</details>

### Paired verification

The [verification run](https://github.com/aglose/tandoor/actions/runs/52820822369)
compared `2532fdb` with `71157d5`. Dispatch `optimized-edits` to compare
that baseline with the checked-out engine. Each of two fresh four-CPU
runners uses Zulu 21, four threads and a 6 GiB heap. Each engine starts
with fresh project outputs for every pair and builds the original APK
offline, then adds the same kept Kotlin class and rebuilds. The order
reverses every pair and starts differently on the two runners. The action
cache stays off. Preparation and clean verification are outside the timer.

Only the one-shot shrink JVM gets `-XX:FreqInlineSize=100`. This changes
HotSpot's own compilation budget, leaving R8's program optimization rules,
threads and heap alone. Median paired time fell **11.7% and 12.2% after
the edit** and **5.1% and 4.9% cold**. Every pair improved, though one
cold pair saved only 1.1%. Maximum cold RSS rose by 38 MiB on runner 0.
The result is specific to this app and runner class. The experiment
compared two Tandoor versions, so it gives no new margin against Gradle.

Every signed APK, final Compose and R8 mapping, and API 28 and 31 install
profile matched across engines and runners for its source state. Both
engines' clean builds of the edited sources also matched the incremental
builds. The signed APK hashes matched those of the earlier Gradle comparison.

Values are baseline / candidate. Times are medians in seconds. Changes
are medians of the three within-pair percentages. RSS is the maximum
individual process reading in MiB.

| Runner | Phase | Wall | Wall change | Shrink | Shrink change | Peak RSS |
|---|---|---:|---:|---:|---:|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505842554) | cold | 399.7 / 379.3 | -5.1% | 223.3 / 200.6 | -10.2% | 5215 / 5253 |
| [0](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505842554) | edit | 241.9 / 216.5 | -11.7% | 223.4 / 197.8 | -12.6% | 4266 / 4227 |
| [1](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505841681) | cold | 268.2 / 254.4 | -4.9% | 154.6 / 141.4 | -9.2% | 5266 / 5204 |
| [1](https://github.com/aglose/tandoor/actions/runs/52820822369/job/163505841681) | edit | 173.6 / 153.5 | -12.2% | 159.9 / 140.0 | -13.3% | 4274 / 4273 |

<details>
<summary>Every pair, baseline / candidate</summary>

| Runner | Phase | Pair | First | Wall (s) | Wall change | Shrink (s) | Peak RSS (MiB) | Minimum available (MiB) |
|---|---|---:|---|---:|---:|---:|---:|---:|
| 0 | cold | 1 | baseline | 399.403 / 395.103 | -1.1% | 223.3 / 210.5 | 5031 / 5253 | 9915 / 9666 |
| 0 | cold | 2 | candidate | 400.929 / 379.258 | -5.4% | 223.4 / 200.6 | 5067 / 5148 | 9888 / 9775 |
| 0 | cold | 3 | baseline | 399.749 / 379.183 | -5.1% | 222.9 / 199.7 | 5215 / 5202 | 9719 / 9714 |
| 0 | edit | 1 | baseline | 247.316 / 216.542 | -12.4% | 228.6 / 197.8 | 4239 / 4208 | 10726 / 10746 |
| 0 | edit | 2 | candidate | 241.522 / 220.528 | -8.7% | 223.2 / 202.0 | 4225 / 4199 | 10705 / 10737 |
| 0 | edit | 3 | baseline | 241.875 / 213.667 | -11.7% | 223.4 / 195.3 | 4266 / 4227 | 10666 / 10698 |
| 1 | cold | 1 | candidate | 268.506 / 256.670 | -4.4% | 154.6 / 143.2 | 5151 / 5204 | 9499 / 9467 |
| 1 | cold | 2 | baseline | 267.681 / 254.438 | -4.9% | 155.8 / 141.4 | 5217 / 5136 | 9450 / 9526 |
| 1 | cold | 3 | candidate | 268.220 / 251.622 | -6.2% | 154.3 / 140.0 | 5266 / 5172 | 9381 / 9474 |
| 1 | edit | 1 | candidate | 168.147 / 156.815 | -6.7% | 154.8 / 143.1 | 4251 / 4239 | 10429 / 10442 |
| 1 | edit | 2 | baseline | 173.616 / 151.027 | -13.0% | 159.9 / 137.7 | 4245 / 4273 | 10433 / 10399 |
| 1 | edit | 3 | candidate | 174.811 / 153.488 | -12.2% | 161.5 / 140.0 | 4274 / 4250 | 10405 / 10443 |

</details>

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

## Clean debug builds

`gh workflow run engine-homesafe.yml --ref BRANCH -f suite=clean` builds the debug
APK of HomeSafe
[`915a19c`](https://github.com/codeAbode87/HomeSafe/commit/915a19c197659afcdc3ea7a8fa997384a8fb5baa)
with the engine before these changes (main at `aa5f23c`) and with the branch. Four runners do
this side by side, two with four threads and a 6 GiB heap and two with two threads and
3 GiB, as in HomeSafe's CI. Every build gets a new checkout, one compiler JVM
(`--once`) and a store that holds only downloads, so all 232 libraries are converted
to dex. The order alternates. Another setting also has the converted libraries of an
earlier build in its action cache and nothing else. Next, each engine gets all actions
that its own first build left, as in a job that restores main's outputs. All APKs of a
shard must have the same bytes. Then both engines build an unchanged tree and two small
edits five times in turn, and the last edited APK must equal that of a clean build.

### Where the time goes

These numbers are from [a run](https://github.com/aglose/tandoor/actions/runs/52814037305)
of the engine before the changes. Thread-seconds by kind of step:

| Steps | 4 threads, EPYC 9V74 | 2 threads, Xeon 6975P-C |
|---|---:|---:|
| Kotlin | 307 | 178 |
| Libraries to dex | 131 | 77 |
| Modules to dex | 76 | 43 |
| KSP | 20 | 6 |
| Resources, linking, manifests | 3 | 3 |
| Merging, packaging and signing | under 1 | under 1 |
| Wall time (s) | 157–161 | 153–154 |

- The first build, which also downloads, took only 2 to 3 seconds longer than later ones.
- With two threads, both are busy to the end, so only less work helps.
- With four threads, 154 of 157 seconds were one chain: `:resources` resources 1.8,
  `:resources` Kotlin 61.0, `core-model` 4.3, `core-data` 15.9, `shared` 10.0, `kit` 4.6,
  `fitness` 32.9, its dex 10.2 and the APK 0.2, and some short steps between them. The
  first Kotlin compilation took 61 seconds next to three conversions of libraries, and
  35 seconds if they were converted already. A hosted runner with four CPUs has two cores,
  and two threads on one core slow each other down.
- Memory never held a step back. At least 8.4 GiB stayed free with four threads and
  10.8 GiB with two.

### What changed

1. **The action cache keeps converted libraries.** Before, they were only in the store's
   `dex` folder, so a job that restored `actions` converted all of them again.
2. **Libraries are converted on threads that nothing else needs,** if Tandoor has more
   threads than the machine has cores. A conversion then starts only if no other step could,
   and leaves one core to the others: on these runners one runs at a time while anything
   else does. With as many threads as cores nothing changes.

### Results

[The final run](https://github.com/aglose/tandoor/actions/runs/52853981776), three
rounds. Changes are medians of pairs on one runner. All 16 of these builds on a runner,
with and without restored actions, had the same APK bytes.

| Runner | Before (s) | Now (s) | Change | Now, with converted libraries (s) | Change |
|---|---|---|---:|---|---:|
| [0](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416491), 4 threads, EPYC 9V74 | 156.1 / 156.6 / 156.5 | 150.7 / 149.9 / 150.7 | -3.7% | 131.7 / 129.9 / 130.1 | -16.9% |
| [1](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416777), 2 threads, Xeon 6975P-C | 156.9 / 154.0 / 155.0 | 158.9 / 157.3 / 154.9 | +1.3% | 137.1 / 135.6 / 133.3 | -12.6% |
| [2](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416542), 4 threads, EPYC 9V74 | 159.6 / 161.2 / 161.2 | 154.3 / 153.6 / 154.1 | -4.5% | 135.7 / 136.6 / 135.2 | -15.2% |
| [3](https://github.com/aglose/tandoor/actions/runs/52853981776/job/163618416273), 2 threads, EPYC 9V74 | 166.0 / 165.5 / 166.3 | 169.7 / 165.7 / 167.2 | +0.5% | 141.2 / 141.0 / 141.3 | -15.0% |

With four threads `:resources` Kotlin now takes 39 instead of 61 seconds, `shared` is
compiled after 75 instead of 93 to 96 and `fitness` after 115 instead of 132 to 137. The
conversions end last, with the build, rather than after 60 seconds. The machine spent 5%
less CPU time (519 against 545 seconds) and is busy to the end, so the chain is no longer the limit.
With two threads change 2 does nothing and the differences are noise.

Converted libraries saved 12.6% to 16.9% here, and 13.6% to 20.2% in eight more jobs of runs
[1](https://github.com/aglose/tandoor/actions/runs/52832541401) and
[2](https://github.com/aglose/tandoor/actions/runs/52836148391). They take 61.4 MB in the
action cache, or 22.2 MB of the 67.4 MB that a compressed cache entry with everything
now has (45.2 MB before). That is 18 to 35 seconds of work, so it pays for itself on any
connection above about 1 MB/s, and there is no switch for it.

With all actions of an earlier build, 290 of 372 steps are restored instead of 57. What
was left before was converting libraries:

| Runner | Before (s) | Now (s) | Change |
|---|---|---|---:|
| 0 | 35.9 / 36.1 / 35.7 | 0.93 / 0.93 / 0.92 | -97.4% |
| 1 | 36.7 / 36.9 / 36.8 | 1.03 / 1.02 / 1.04 | -97.2% |
| 2 | 36.7 / 36.5 / 36.7 | 0.94 / 0.94 / 0.94 | -97.4% |
| 3 | 41.7 / 41.4 / 41.5 | 1.25 / 1.25 / 1.24 | -97.0% |

Small edits in a tree that was built before, medians of five, before / now in
seconds. The 6.4% on runner 2 are 10 ms, and did not show on the others:

| Runner | Unchanged | Edit in `fitness` | Edit in `core-model` |
|---|---|---|---|
| 0 | 0.156 / 0.150, -3.2% | 27.822 / 27.892, +0.5% | 9.524 / 9.581, +0.5% |
| 1 | 0.137 / 0.137, +0.0% | 27.147 / 27.032, -0.2% | 8.766 / 8.668, -0.0% |
| 2 | 0.152 / 0.163, +6.4% | 29.036 / 29.168, -0.2% | 10.001 / 10.076, -0.9% |
| 3 | 0.175 / 0.178, +1.1% | 27.653 / 27.686, -0.4% | 9.429 / 9.457, +0.0% |

For change 2 [a run](https://github.com/aglose/tandoor/actions/runs/52842422626) compared
three rules on four runners, all with four threads (its check of the synthetic fixtures
failed because the settings in the script had other names):

| Runner | Two at a time, longest step first | Two at a time, others first | One at a time, others first (chosen) |
|---|---:|---:|---:|
| EPYC 7763 | -1.5% | -3.5% | -4.5% |
| EPYC 9V74 | -2.5% | -3.3% | -5.4% |
| Xeon 6973P-C | -1.4% | -1.9% | -5.2% |
| Xeon 8370C | -4.6% | -5.7% | -6.7% |

### Tried and rejected

A change had to save about 3% on two runners. The APKs were the same unless noted. Runs:
[A](https://github.com/aglose/tandoor/actions/runs/52814037305),
[B](https://github.com/aglose/tandoor/actions/runs/52823851077), three rounds on each of
four runners. Changes are medians of pairs on each runner.

| Idea | Four threads | Two threads | Run |
|---|---|---|---|
| Full JIT (C2) for the compilers | +59% and +75% | +28% and +31% | A |
| Heap at full size from the start, larger first metaspace | -1.0% and -0.1% | -1.4% and -0.4% | A |
| Four JIT threads | -1.4% and +0.7% | +0.4% twice | B |
| Holding conversions back with two threads as well | see change 2 | +0.8% to +1.7% | B |
| Shorter code for Compose resource paths | -2.2% and -1.9% | -0.6% and -1.0% | B |

- **Compose resource paths.** `:resources` starts the critical path. Joining the constant
  parts of each path in the generated source cut its compile time on one machine from 13.9
  to 12.4 seconds with the same classes, but little of that arrived in the whole build.
  Explicit types and imports in that source saved nothing. `emptySet()` instead of
  `setOf()` changed 55 classes.
- **A class archive (CDS) for the compiler process.** A third compilation of the same
  module in one JVM took as long as the first (14.3, 12.9 and 13.7 seconds), so starting
  up is not what costs time.
- **No verification of bytecode.** The build failed.
- **Several backend threads in Kotlin** (`-Xbackend-threads`). Kotlin 2.5.0 generated wrong code.
- **Compression, signing, linking, downloads and memory estimates** take too little time
  or never hold a step back, as shown above.
- **Splitting `:resources` or compiling against its header first** was not tried. Both add
  work, which costs time with two threads.
