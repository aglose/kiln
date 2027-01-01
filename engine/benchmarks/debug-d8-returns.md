# Reusing a D8 merge on a local debug edit

On DuckDuckGo, every timed return to an earlier edit was faster across
ten paired sessions. The median reduction within pairs was 40–42% for undo,
26–31% for redo with a resource edit and 37% for branch return. Unchanged
builds were slower in all ten pairs. Only redo with a resource edit reached
the 75% reduction target among the three returns on the Gradle runner.

The server still dexes changed classes and updates the desugaring graph.
For an edited debug app it hashes the ordered paths and bytes D8 would merge.
The key also covers the loaded tool, locked settings and minimum SDK. A hit
writes the same DEX and removes obsolete files. Each worker retains at most
two complete results, up to 24 MiB each. A merge that emitted a warning is never kept.

## DuckDuckGo playDebug

[Five sessions](https://github.com/aglose/tandoor/actions/runs/52999875268/job/164109510669)
on one hosted four-CPU Ubuntu runner, with the same comparison repeated
[under two CPUs and 8 GiB](https://github.com/aglose/tandoor/actions/runs/53026664551/job/164198093110).
Both engines used [c182c62](https://github.com/aglose/tandoor/commit/c182c62e30cdbefa5f39579db63d92aebdfd0381)
including Kotlin undo. The [harness](https://github.com/aglose/tandoor/commit/180bf46c8727a307ccecd1cc77f6e98b587c5744)
copied only the three D8 production files from [0533eb8](https://github.com/aglose/tandoor/commit/0533eb8eebc6678399a431a3cb486013741fd4a3)
over that base. Both arms predate the faster APK replacement in #132 and
warning replay in #142. After timing, the helpers moved to preserve source
positions in Kotlin metadata diagnostics. These numbers describe the pinned builds.

The [local race](../LOCAL-RACE.md) used DuckDuckGo `ab60c8c`, JDK 21,
offline builds and separate stores. A warm-up string edit precedes each
unchanged build. Undo returns to that warm state. Redo reapplies the string
change **and** edits a resource on branch B. Branch return revisits B after A.
The harness compared signed APK hashes between engines after every edit,
with earlier hashes on return and with a fresh cache-disabled build of B
after each round.

The tables give median wall seconds. Percentages compare each candidate
with its paired control, then take the median and range. The target is one
quarter of tuned Gradle time. A positive gap is time still to save.

### Four CPUs

Gradle used its project settings after three tuning edits took 49.195,
37.409 and 34.101 s against 65.052, 43.372 and 36.617 s with the 6 GiB
in-process setting. The first round ran Gradle, control, then candidate.
The order reversed each round.

| Edit | Gradle (s) | Before (s) | After (s) | Paired change | Range | After minus one quarter of Gradle (s) |
|---|---:|---:|---:|---:|---:|---:|
| Restart | 28.561 | 1.124 | 0.914 | -4.3% | -23.4 to +11.5% | -6.226 |
| Unchanged | 9.034 | 0.466 | 0.501 | +8.0% | +5.8 to +12.2% | -1.757 |
| App string | 55.266 | 30.394 | 31.102 | -1.0% | -1.3 to +7.3% | +17.285 |
| Undo | 10.154 | 5.337 | 3.214 | -39.8% | -42.2 to -35.0% | +0.676 |
| Redo + resource | 16.440 | 5.542 | 4.030 | -26.1% | -29.9 to -4.3% | -0.080 |
| Branch return | 6.803 | 5.371 | 3.303 | -36.6% | -40.4 to -36.4% | +1.602 |

<details>
<summary>Every round, in seconds</summary>

| Edit | Gradle | Before | After |
|---|---|---|---|
| Restart | 27.802 / 30.346 / 28.407 / 28.656 / 28.561 | 6.970 / 2.442 / 1.124 / 0.887 / 0.891 | 6.401 / 2.723 / 0.861 / 0.914 / 0.854 |
| Unchanged | 8.613 / 9.124 / 8.902 / 9.034 / 9.311 | 0.472 / 0.461 / 0.466 / 0.469 / 0.453 | 0.510 / 0.500 / 0.501 / 0.496 / 0.508 |
| App string | 55.266 / 56.085 / 53.633 / 51.963 / 57.116 | 30.394 / 28.991 / 32.301 / 30.286 / 31.173 | 30.058 / 31.102 / 31.980 / 29.907 / 32.133 |
| Undo | 10.120 / 10.697 / 9.788 / 10.154 / 10.199 | 5.502 / 5.337 / 5.285 / 5.236 / 5.519 | 3.178 / 3.214 / 3.075 / 3.404 / 3.530 |
| Redo + resource | 16.450 / 17.280 / 15.767 / 16.250 / 16.440 | 5.818 / 5.386 / 5.542 / 5.591 / 5.303 | 5.571 / 3.975 / 4.095 / 3.918 / 4.030 |
| Branch return | 6.815 / 6.717 / 6.848 / 6.711 / 6.803 | 5.487 / 5.371 / 5.163 / 5.197 / 5.396 | 3.484 / 3.199 / 3.272 / 3.303 / 3.407 |

</details>

All 15 timed returns hit. Median dex step time went from 2.452 to 0.264 s
on undo, 2.431 to 0.262 s on redo and 2.279 to 0.252 s on branch return.
On branch return Kotlin restoration still took 1.268 s and packaging 1.083 s.
A fresh string change missed as intended and still spent 26.155 s in Kotlin.
All five unchanged runs lost time, 35 ms at the medians, with zero build steps.
The peak sampled process RSS sums were 4,509 MiB before, 4,532 after and
8,377 for Gradle.

### Two CPUs and 8 GiB

[The first attempt](https://github.com/aglose/tandoor/actions/runs/52999875268/job/164109510800)
exited 143 during Gradle warm-up after both engine builds completed.
The [repeat](https://github.com/aglose/tandoor/commit/d37e295ab9421d9267dc2c7495ac35f5a231a726)
ran only the paired engines, starting with the candidate and reversing
each round. There is no Gradle comparison for this runner.

| Edit | Before (s) | After (s) | Paired change | Range |
| --- | ---: | ---: | ---: | ---: |
| Restart | 1.263 | 1.545 | +22.2% | -11.7 to +25.1% |
| Unchanged | 0.690 | 0.780 | +11.9% | +7.4 to +15.7% |
| App string | 35.196 | 35.269 | -0.5% | -1.2 to +1.5% |
| Undo | 5.079 | 2.903 | -42.4% | -46.2 to -41.6% |
| Redo + resource | 5.566 | 3.794 | -31.4% | -37.2 to -30.7% |
| Branch return | 4.706 | 2.955 | -37.4% | -38.0 to -34.3% |

<details>
<summary>Every round, in seconds</summary>

| Edit | Before | After |
|---|---|---|
| Restart | 1.731 / 1.263 / 1.237 / 1.249 / 1.290 | 1.528 / 1.545 / 1.511 / 1.563 / 1.552 |
| Unchanged | 0.700 / 0.686 / 0.690 / 0.688 / 0.726 | 0.776 / 0.794 / 0.773 / 0.791 / 0.780 |
| App string | 34.835 / 35.151 / 35.510 / 35.196 / 35.819 | 34.674 / 34.735 / 35.269 / 35.724 / 36.145 |
| Undo | 5.041 / 4.990 / 5.141 / 5.079 / 5.391 | 2.945 / 2.902 / 2.808 / 2.928 / 2.903 |
| Redo + resource | 6.040 / 5.387 / 5.563 / 5.682 / 5.566 | 3.794 / 3.697 / 3.854 / 3.940 / 3.781 |
| Branch return | 4.679 / 4.738 / 4.737 / 4.642 / 4.706 | 3.075 / 2.964 / 2.952 / 2.955 / 2.917 |

</details>

All 15 timed returns hit. Median dex step time went from 2.453 to 0.342 s
on undo, 2.783 to 0.403 s on redo and 2.116 to 0.322 s on branch return.
Peak sampled RSS across the timed cases fell from 3,334 to 3,112 MiB.
The unchanged median rose by 90 ms. Restart lost four of five pairs and
its median rose by 281 ms. Neither case executed a dex step. The harness
uses separate trees and stores for the two binaries, so these measurements
cannot isolate the cause of those differences.

## Screening results

The [16 MiB limit](https://github.com/aglose/tandoor/actions/runs/52988662282)
gave zero hits. The app's merged DEX occupied 18,528,956 bytes. This screen
compared `99a8cec` and `7bb0d25` without Gradle. The first pair ran the
control first. Peak sampled RSS was 5,355 MiB before and 5,457 after.

<details>
<summary>Every round, in seconds</summary>

| Edit | Before | After |
|---|---|---|
| Restart | 1.228 / 1.009 | 1.017 / 1.056 |
| Unchanged | 0.615 / 0.581 | 0.676 / 0.620 |
| App string | 47.378 / 57.925 | 49.136 / 48.241 |
| Undo | 25.994 / 27.633 | 26.781 / 26.226 |
| Redo + resource | 23.499 / 22.550 | 22.842 / 23.015 |
| Branch return | 20.180 / 19.330 | 19.379 / 19.837 |

</details>

Before the five rounds on four CPUs, an extra pair with the 24 MiB cap
checked undo and redo without a resource change. Both hit. Control and
candidate took 62.276 and 60.973 s for the first edit, 29.819 and 30.800 s
for the second, 5.323 and 3.450 s for undo, 5.059 and 3.167 s for redo,
and 23.726 and 24.041 s to reset. Peak sampled RSS was 4,461 and 4,453 MiB.
